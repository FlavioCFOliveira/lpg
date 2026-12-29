//! Hostile import files (rmp #385, #387, #398, #399, #400): deeply nested
//! type names and lists, records larger than the memory cap, a dump whose
//! checksums hold and whose catalog does not, GraphML defaults that
//! expand a small document, and many new names. Each ends in a refused
//! import that leaves no graph data, or in a graph that works.

use rand::RngExt;

use super::super::dump::{Dump, DumpCatalog, DumpWriter, Memory, Scope, verify};
use super::super::files::{RECORD_FREE, TEXT_COPIES};
use super::super::model::{Pos, Source, Tokens, resolve};
use super::*;
use crate::auth::{Action, Object, Request};
use crate::catalog::{Definition, Kind as ObjectKind, MAX_NAME, TOKEN_BATCH};
use crate::index::{Entity, SchemaDef, SchemaKind};
use crate::query::exec::Params;
use crate::query::exec::tests::support::{rows, rows_in};
use crate::storage::fault::{FaultStorage, Kind};
use crate::test_support::{child, lpg_test};
use crate::tx::status::{Reason, Status};
use crate::types::record;

const MODES: [ImportMode; 2] = [ImportMode::Transactional, ImportMode::FastLoad];

/// The nested levels of the deep inputs: rmp #385 overflowed a 2 MiB stack
/// with 200 000.
const DEEP: usize = 200_000;

/// An input file of `format` in `dir` and the request that imports it into
/// the default graph. A CSV text is a node file.
fn write_input(dir: &Path, format: Format, text: &[u8], mode: ImportMode) -> ImportRequest {
    std::fs::write(dir.join("in"), text).unwrap();
    let _ = std::fs::remove_file(dir.join("r"));
    let mut req = match format {
        Format::Csv => {
            ImportRequest::csv("/public/lpg", dir, vec![InputFile::new("in")], vec![], "r")
        }
        f => ImportRequest::new(f, ImportTarget::Graph("/public/lpg".into()), dir, "in", "r"),
    };
    req.mode = mode;
    req
}

/// The nodes and edges of the default graph.
fn size(e: &Engine) -> (u64, u64) {
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let mut n = [0u64; 2];
    for (n, t) in n.iter_mut().zip([g.nodes, g.edges]) {
        tx.scan_prefix(t, b"", |_, _| {
            *n += 1;
            true
        })
        .unwrap();
    }
    tx.abort();
    (n[0], n[1])
}

/// The import of `text` fails with `code` in both modes and leaves the
/// default graph empty and intact.
fn refused(e: &Engine, dir: &Path, format: Format, text: &[u8], code: &str, what: &str) {
    for mode in MODES {
        let err = import(e, &write_input(dir, format, text, mode)).expect_err(what);
        assert_eq!(err.code(), code, "{what} {mode:?}: {err}");
        assert_eq!(size(e), (0, 0), "{what} {mode:?}: graph data left");
    }
}

// ---------------------------------------------------------------------------
// rmp #385: nested type names.

/// The deep inputs of each text format: a type name of [`DEEP`] nested
/// lists wherever the format takes one.
fn deep_inputs() -> Vec<(Format, String, &'static str)> {
    let t = format!("{}INTEGER{}", "LIST<".repeat(DEEP), ">".repeat(DEEP));
    let xml = |key: &str, data: &str| {
        format!(
            "<graphml xmlns=\"http://graphml.graphdrawing.org/xmlns\" \
             xmlns:l=\"https://crates.io/crates/lpg/graphml\">\
             <key id=\"k\" attr.name=\"x\"{key}/><graph><node id=\"1\">\
             <data key=\"k\"{data}>[]</data></node></graph></graphml>"
        )
        .replace("lpg:type", "l:type")
    };
    let escaped = t.replace('<', "&lt;").replace('>', "&gt;");
    let attr = format!(" lpg:type=\"{escaped}\"");
    vec![
        (Format::Csv, format!(":ID,x:lpg:{t}\n1,[]\n"), "CSV header"),
        (
            Format::Csv,
            format!(":ID,x:lpg:annotated\n1,{t}:[]\n"),
            "CSV annotated value",
        ),
        (
            Format::Csv,
            format!(":ID,x:lpg:LIST<ANY>\n1,[{t} '[]']\n"),
            "CSV typed element",
        ),
        (
            Format::JsonLines,
            format!(
                "{{\"type\":\"node\",\"id\":\"1\",\"properties\":\
                 {{\"x\":{{\"$lpg_type\":\"{t}\",\"$value\":\"[]\"}}}}}}\n"
            ),
            "JSON Lines tag",
        ),
        (Format::GraphMl, xml(&attr, ""), "GraphML key"),
        (Format::GraphMl, xml("", &attr), "GraphML data"),
    ]
}

/// A graph-scope dump of one node whose property is a list nested
/// [`DEEP`] times: a dump has no type names, its nesting is in its values.
fn deep_dump() -> Vec<u8> {
    let list = |v: Value| Value::List(vec![v].into());
    let mut one = Vec::new();
    record::encode_value(&list(Value::Null), &mut one).unwrap();
    let mut null = Vec::new();
    record::encode_value(&Value::Null, &mut null).unwrap();
    let nest = one.strip_suffix(&null[..]).unwrap().to_vec();
    let mut rec = Vec::new();
    record::encode(&[], &[(7, list(Value::Null))], &mut rec).unwrap();
    rec.truncate(rec.len() - null.len());
    for _ in 1..DEEP {
        rec.extend_from_slice(&nest);
    }
    rec.extend_from_slice(&null);
    let catalog = DumpCatalog {
        tokens: vec![(7, TokenKind::PropertyKey, "x".into())],
        objects: Vec::new(),
    };
    let mut b = Vec::new();
    let mut w = DumpWriter::new(&mut b, Scope::Graph, &catalog).unwrap();
    w.node(0, 1, &rec).unwrap();
    w.finish(&[]).unwrap();
    b
}

/// rmp #385: type names, and dump values, of 200 000 nested lists fail each
/// import with a GQLSTATUS error on a 2 MiB stack and leave no graph data;
/// the fuzz entry points read them too. The cases run in a child process,
/// since an overflow aborts it.
#[test]
fn nested_type_names_fail_every_import_on_a_small_stack() {
    const NAME: &str = "nested_type_names_fail_every_import_on_a_small_stack";
    let formats = [
        Format::Csv,
        Format::JsonLines,
        Format::GraphMl,
        Format::Dump,
    ];
    let Some(role) = child::role() else {
        let failed: Vec<String> = formats
            .iter()
            .map(|f| (f, format!("{f:?}")))
            .filter_map(|(f, role)| {
                let out = child::run(&child::test_path(module_path!(), NAME), &role, &[]);
                (!out.status.success()).then(|| {
                    let err = String::from_utf8_lossy(&out.stderr);
                    format!("{f:?}: {:?}\n{err}", out.status)
                })
            })
            .collect();
        assert!(failed.is_empty(), "{}", failed.join("\n"));
        return;
    };
    let mine = formats.into_iter().find(|f| format!("{f:?}") == role);
    let mine = mine.expect("a format's name");
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            let (d, e) = crate::tx::tests::db();
            let dir = files_dir(&d, "x");
            for (format, text, what) in deep_inputs() {
                if format != mine {
                    continue;
                }
                eprintln!("{what}");
                let code = if what == "CSV typed element" {
                    "22018"
                } else {
                    "22N05"
                };
                refused(&e, &dir, format, text.as_bytes(), code, what);
                let read = match format {
                    Format::Csv => super::super::csv::read_all,
                    Format::JsonLines => super::super::jsonl::read_all,
                    _ => super::super::graphml::read_all,
                };
                assert_eq!(read(text.as_bytes()), 0, "{what}");
            }
            if mine == Format::Dump {
                let dump = deep_dump();
                refused(&e, &dir, Format::Dump, &dump, "22N05", "native dump");
                super::super::dump::read_all(&dump).unwrap();
            }
            assert_intact(&e, "after the refused imports");
        })
        .unwrap()
        .join()
        .unwrap();
}

// ---------------------------------------------------------------------------
// rmp #387: the memory of a record.

/// Memory of an import outside the memory cap, at most, as TS-26 Memory
/// states: [`RECORD_FREE`] for the record, and the fixed buffers.
const ALLOWANCE: u64 = 2 << 20;

const CAP: u64 = 64 << 20;

/// The most heap this thread held during `f`, above what it held before,
/// and the memory charged to the cap meanwhile.
fn heap(e: &Engine, f: impl FnOnce()) -> (u64, u64) {
    let before = e.accountant().used();
    e.accountant().reset_peak();
    let held = allocation_counter::measure(f).bytes_max;
    (held, e.accountant().peak().saturating_sub(before))
}

/// rmp #387: in each text format a record larger than the cap fails with
/// 51N72, in both modes, with the thread's heap never above the cap and the
/// allowance, and leaves no graph data. The 50 MiB array of the audit took
/// 2 061 MiB.
#[test]
fn a_record_beyond_the_cap_fails_with_51n72_within_the_cap() {
    let (d, e) = crate::tx::tests::db_with_cap(CAP);
    let dir = files_dir(&d, "x");
    let zeros = "0,".repeat(25 << 20);
    let long = "x".repeat(100 << 20);
    let json =
        |v: &str| format!("{{\"type\":\"node\",\"id\":\"1\",\"properties\":{{\"x\":{v}}}}}\n");
    let xml = |ty: &str, v: &str| {
        format!(
            "<graphml xmlns:l=\"https://crates.io/crates/lpg/graphml\">\
             <key id=\"k\" attr.name=\"x\"{ty}/>\
             <graph><node id=\"1\"><data key=\"k\">{v}</data></node></graph></graphml>"
        )
    };
    let list = format!("[{zeros}0]");
    let short = format!("{}]", &list[..2 << 20]);
    let list_type = " l:type=\"LIST&lt;INTEGER>\"";
    let cases = [
        (Format::JsonLines, json(&list), "JSON array"),
        (
            Format::JsonLines,
            json(&format!("\"{long}\"")),
            "JSON string",
        ),
        (
            Format::JsonLines,
            json(&format!(
                "{{\"$lpg_type\":\"LIST<INTEGER>\",\"$value\":\"{short}\"}}"
            )),
            "JSON tagged list",
        ),
        (Format::JsonLines, long.clone(), "text without a line end"),
        (Format::Csv, format!(":ID,x\n1,{long}\n"), "CSV field"),
        (
            Format::Csv,
            format!(":ID,x:int[]\n1,{}0\n", zeros.replace(',', ";")),
            "CSV array",
        ),
        (
            Format::Csv,
            format!(":ID,x\n1,\"{}\n", "a\n".repeat(50 << 20)),
            "CSV open quote",
        ),
        (
            Format::Csv,
            format!(":ID{}\n", ",a:int".repeat(1 << 20)),
            "CSV header",
        ),
        (Format::GraphMl, xml("", &long), "GraphML text"),
        (Format::GraphMl, xml(list_type, &short), "GraphML list"),
        (
            Format::GraphMl,
            format!("<graphml><!--{long}--></graphml>"),
            "GraphML comment",
        ),
        (
            Format::GraphMl,
            // Elements of another namespace, which are read at any depth.
            format!(
                "<graphml xmlns:y=\"urn:y\">{}",
                format!("<y:{}>", &long[..1 << 20]).repeat(100)
            ),
            "GraphML open elements",
        ),
    ];
    for (format, text, what) in &cases {
        let (held, _) = heap(&e, || {
            refused(&e, &dir, *format, text.as_bytes(), "51N72", what);
        });
        // `refused` itself holds only the names of its files.
        assert!(held <= CAP + ALLOWANCE, "{what}: {held} bytes of heap");
        assert!(e.accountant().peak() <= CAP, "{what}");
    }
    assert_intact(&e, "after the refused imports");
}

/// rmp #387: records that fit the cap import, and the heap they take
/// beyond the memory charged for them stays within the allowance: the
/// estimates ([`RECORD_FREE`], `ITEM`, `JSON_ITEM`, `DATA_MEMORY`, ...)
/// cover what each shape of record really takes.
#[test]
fn the_charge_of_a_record_covers_its_memory() {
    let big = |unit: &str, n: usize| unit.repeat(n);
    let json =
        |props: String| format!("{{\"type\":\"node\",\"id\":\"1\",\"properties\":{{{props}}}}}\n");
    let xml = |ty: &str, body: &str| {
        format!(
            "<graphml xmlns:l=\"https://crates.io/crates/lpg/graphml\">\
             <key id=\"k\" attr.name=\"x\"{ty}/>\
             <graph><node id=\"1\">{body}</node></graph></graphml>"
        )
    };
    let data = |v: &str| format!("<data key=\"k\">{v}</data>");
    let fields = |n: usize, f: &dyn Fn(usize) -> String| -> String {
        (0..n).map(f).collect::<Vec<_>>().join(",")
    };
    let cases = [
        (
            Format::JsonLines,
            json(format!("\"x\":[{}0]", big("0,", 100_000))),
            "ints",
        ),
        (
            Format::JsonLines,
            json(format!("\"x\":[{}1.5]", big("1.5,", 100_000))),
            "floats",
        ),
        (
            Format::JsonLines,
            json(format!("\"x\":[{}\"a\"]", big("\"a\",", 100_000))),
            "strings",
        ),
        (
            Format::JsonLines,
            json(format!("\"x\":[{}\"\"]", big("\"\",", 100_000))),
            "empty strings",
        ),
        (
            Format::JsonLines,
            json(format!("\"x\":\"{}\"", big("x", 8 << 20))),
            "text",
        ),
        (
            Format::JsonLines,
            json(format!("\"x\":\"{}\"", big("\\n", 4 << 20))),
            "escapes",
        ),
        (
            Format::JsonLines,
            json(fields(20_000, &|i| format!("\"p{i}\":0"))),
            "properties",
        ),
        (
            Format::JsonLines,
            json(format!(
                "\"x\":{{\"$lpg_type\":\"LIST<INTEGER>\",\"$value\":\"[{}0]\"}}",
                big("0,", 100_000)
            )),
            "tagged ints",
        ),
        (
            Format::JsonLines,
            json(format!(
                "\"x\":{{\"$lpg_type\":\"LIST<STRING>\",\"$value\":\"[{}'a']\"}}",
                big("'a',", 100_000)
            )),
            "tagged strings",
        ),
        (
            Format::Csv,
            format!(":ID,x:int[]\n1,{}0\n", big("0;", 100_000)),
            "CSV ints",
        ),
        (
            Format::Csv,
            format!(":ID,x:string[]\n1,{}a\n", big("a;", 100_000)),
            "CSV strings",
        ),
        (
            Format::Csv,
            format!(":ID,x\n1,{}\n", big("x", 8 << 20)),
            "CSV text",
        ),
        (
            Format::Csv,
            format!(":ID,x\n1,\"{}\"\n", big("\"\"\n", 2 << 20)),
            "CSV quotes",
        ),
        (
            Format::Csv,
            format!(":ID,:LABEL\n1,{}a\n", big("a;", 100_000)),
            "CSV labels",
        ),
        (
            Format::Csv,
            format!(":ID,x:lpg:LIST<INTEGER>\n1,\"[{}0]\"\n", big("0,", 100_000)),
            "CSV lpg list",
        ),
        (
            Format::Csv,
            format!(
                ":ID,{}\n1{}\n",
                fields(20_000, &|i| format!("p{i}:int")),
                big(",1", 20_000)
            ),
            "CSV columns",
        ),
        (
            Format::GraphMl,
            xml("", &data(&big("x", 8 << 20))),
            "GraphML text",
        ),
        (
            Format::GraphMl,
            xml("", &data(&big("&amp;", 1 << 20))),
            "GraphML entities",
        ),
        (
            Format::GraphMl,
            xml(
                " l:type=\"LIST&lt;INTEGER>\"",
                &data(&format!("[{}0]", big("0,", 100_000))),
            ),
            "GraphML list",
        ),
        (
            Format::GraphMl,
            {
                let ids = |f: &dyn Fn(u32) -> String| (0..100_000).map(f).collect::<String>();
                let keys = ids(&|i| format!("<key id=\"{i}\" attr.name=\"p{i}\"/>"));
                let data = ids(&|i| format!("<data key=\"{i}\"/>"));
                format!("<graphml>{keys}<node>{data}</node></graphml>")
            },
            "GraphML data",
        ),
        (
            Format::GraphMl,
            {
                let keys: String = (0..20_000)
                    .map(|i| {
                        format!("<key id=\"{i}\" attr.name=\"p{i}\"><default>1</default></key>")
                    })
                    .collect();
                format!("<graphml>{keys}<node/><node/></graphml>")
            },
            "GraphML keys",
        ),
    ];
    let mut over = Vec::new();
    for mode in MODES {
        for (format, text, what) in &cases {
            let (d, e) = crate::tx::tests::db_with_cap(256 << 20);
            let dir = files_dir(&d, "x");
            let mut req = write_input(&dir, *format, text.as_bytes(), mode);
            req.workers = std::num::NonZeroUsize::MIN;
            let mut result = None;
            let (held, charged) = heap(&e, || result = Some(import(&e, &req)));
            let s = result
                .unwrap()
                .unwrap_or_else(|err| panic!("{what} {mode:?}: {err}"));
            println!(
                "RECORD {what} {mode:?}: text {} heap {held} charged {charged}",
                text.len()
            );
            assert!(s.nodes >= 1 && s.invalid == 0, "{what} {mode:?}");
            if held > charged + ALLOWANCE {
                over.push(format!("{what} {mode:?}: heap {held}, charged {charged}"));
            }
        }
    }
    assert!(over.is_empty(), "{over:#?}");
    const { assert!(TEXT_COPIES >= 2 && RECORD_FREE < ALLOWANCE) };
}

/// A graph-scope dump of one node with record `rec`, and the property keys
/// or labels `tokens`.
fn dump_of(tokens: Vec<(u64, TokenKind, String)>, rec: &[u8]) -> Vec<u8> {
    let catalog = DumpCatalog {
        tokens,
        objects: Vec::new(),
    };
    let mut b = Vec::new();
    let mut w = DumpWriter::new(&mut b, Scope::Graph, &catalog).unwrap();
    w.node(0, 1, rec).unwrap();
    w.finish(&[]).unwrap();
    b
}

/// A dump of one node whose property `x` is a list of `n` values `v`.
fn dump_of_list(v: &Value, n: usize) -> Vec<u8> {
    let mut rec = Vec::new();
    record::encode(
        &[],
        &[(7, Value::List(vec![v.clone(); n].into()))],
        &mut rec,
    )
    .unwrap();
    dump_of(vec![(7, TokenKind::PropertyKey, "x".into())], &rec)
}

/// rmp #387: the values of a dump take more memory than its bytes, and are
/// charged for it: a list of small values, of 1 or 2 bytes each in the
/// file, many labels and property keys with long names, and a catalog of
/// many short tokens. The heap stays within the charge and the allowance,
/// and what the cap cannot hold is refused with 51N72 before it exists.
#[test]
fn the_values_of_a_dump_are_charged_at_their_size_in_memory() {
    let nested = |v: Value| Value::List(vec![v].into());
    let many = |kind: TokenKind, n: u64, name: usize| -> Vec<(u64, TokenKind, String)> {
        (1..=n).map(|i| (i, kind, format!("{i:0name$}"))).collect()
    };
    let labels: Vec<u64> = (1..=2_000).collect();
    let props: Vec<(u64, Value)> = (1..=2_000).map(|k| (k, Value::Bool(true))).collect();
    let (mut of_labels, mut of_props, mut empty) = (Vec::new(), Vec::new(), Vec::new());
    record::encode(&labels, &[], &mut of_labels).unwrap();
    record::encode(&[], &props, &mut of_props).unwrap();
    record::encode(&[], &[], &mut empty).unwrap();
    let cases = [
        (dump_of_list(&Value::Int(0), 500_000), "ints"),
        (dump_of_list(&Value::string(""), 500_000), "empty strings"),
        (
            dump_of_list(&nested(Value::Bool(true)), 200_000),
            "nested lists",
        ),
        (
            dump_of_list(
                &Value::Record(vec![(crate::sync::Arc::from(""), Value::Null)].into()),
                200_000,
            ),
            "records",
        ),
        (
            dump_of(many(TokenKind::Label, 2_000, 1_000), &of_labels),
            "labels",
        ),
        (
            dump_of(many(TokenKind::PropertyKey, 2_000, 1_000), &of_props),
            "property keys",
        ),
        (
            dump_of(many(TokenKind::Label, 100_000, 6), &empty),
            "tokens",
        ),
    ];
    let mut over = Vec::new();
    for mode in MODES {
        for (dump, what) in &cases {
            let (d, e) = crate::tx::tests::db_with_cap(256 << 20);
            let dir = files_dir(&d, "x");
            let mut req = write_input(&dir, Format::Dump, dump, mode);
            // A property cannot hold every value a record can.
            req.on_invalid = OnInvalid::Skip;
            req.workers = std::num::NonZeroUsize::MIN;
            let mut result = None;
            let (held, charged) = heap(&e, || result = Some(import(&e, &req)));
            result
                .unwrap()
                .unwrap_or_else(|err| panic!("{what} {mode:?}: {err}"));
            println!("RECORD dump {what} {mode:?}: heap {held} charged {charged}");
            if held > charged + ALLOWANCE {
                over.push(format!("{what} {mode:?}: heap {held}, charged {charged}"));
            }
        }
    }
    assert!(over.is_empty(), "{over:#?}");

    let (d, e) = crate::tx::tests::db_with_cap(CAP);
    let dir = files_dir(&d, "x");
    for (dump, what) in [
        (dump_of_list(&Value::Int(0), 4_000_000), "4 M ints"),
        (
            dump_of(many(TokenKind::Label, 1_000_000, 1), &empty),
            "1 M tokens",
        ),
    ] {
        let (held, _) = heap(&e, || {
            refused(&e, &dir, Format::Dump, &dump, "51N72", what);
        });
        assert!(held <= CAP + ALLOWANCE, "{what}: {held} bytes of heap");
    }
    assert_intact(&e, "after the refused imports");
}

/// rmp #387: the names an import has met are charged and bounded: many
/// valid names, and names too long to be tokens, 1 MB each, which it does
/// not keep.
#[test]
fn the_names_an_import_remembers_are_charged_and_bounded() {
    let node = |i: usize, name: &str| {
        format!("{{\"type\":\"node\",\"id\":\"{i}\",\"properties\":{{\"{name}\":1}}}}\n")
    };
    let valid: String = (0..20_000).map(|i| node(i, &format!("{i:0500}"))).collect();
    let long: String = (0..40)
        .map(|i| node(i, &format!("{}{i}", "0".repeat(1 << 20))))
        .collect();
    for mode in MODES {
        for (text, invalid, what) in [(&valid, 0, "valid"), (&long, 40, "too long")] {
            let (d, e) = crate::tx::tests::db_with_cap(256 << 20);
            let dir = files_dir(&d, "x");
            let mut req = write_input(&dir, Format::JsonLines, text.as_bytes(), mode);
            req.on_invalid = OnInvalid::Skip;
            req.workers = std::num::NonZeroUsize::MIN;
            let mut result = None;
            let (held, charged) = heap(&e, || result = Some(import(&e, &req)));
            assert_eq!(result.unwrap().unwrap().invalid, invalid, "{what} {mode:?}");
            println!("NAMES {what} {mode:?}: heap {held} charged {charged}");
            assert!(
                held <= charged + ALLOWANCE,
                "{what} {mode:?}: heap {held}, charged {charged}"
            );
        }
    }
}

/// rmp #387: each `<data>` of a GraphML element is charged when it ends:
/// 400 000 of them, 6 MB of text, fail with 51N72 while the element is
/// still open, not after all of them are in memory.
#[test]
fn graphml_data_is_charged_as_it_is_read() {
    let (d, e) = crate::tx::tests::db_with_cap(CAP);
    let dir = files_dir(&d, "x");
    // The element never ends: only the charge at each `</data>` can refuse
    // it before the end of the file.
    let text = format!(
        "<graphml><key id=\"k\" attr.name=\"x\"/><graph><node id=\"1\">{}",
        "<data key=\"k\"/>".repeat(400_000)
    );
    let (held, _) = heap(&e, || {
        refused(&e, &dir, Format::GraphMl, text.as_bytes(), "51N72", "data");
    });
    assert!(held <= CAP + ALLOWANCE, "{held} bytes of heap");
}

/// The process's peak resident set in bytes (`VmHWM`).
fn peak_rss() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kib = status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.split_whitespace().next())
        .expect("VmHWM");
    1024 * kib.parse::<u64>().unwrap()
}

/// rmp #387: the memory of a parallel CSV read, on its worker threads too,
/// stays within the cap. 24 records of a list of 1 M items each, read by 8
/// workers, would take over 100 MB per worker without the charge. Measured
/// as the resident set of a child process with one arena, since a thread's
/// allocation count shows nothing of the other threads.
#[test]
fn a_parallel_csv_read_stays_within_the_cap_on_every_thread() {
    const NAME: &str = "a_parallel_csv_read_stays_within_the_cap_on_every_thread";
    // The stacks and buffers of the threads, the write-ahead log's buffers
    // and the retained free memory of the allocator.
    const PROCESS: u64 = 64 << 20;
    if child::role().is_none() {
        let arena = std::ffi::OsStr::new("1");
        let out = child::run(
            &child::test_path(module_path!(), NAME),
            "read",
            &[("MALLOC_ARENA_MAX", arena)],
        );
        println!("{}", String::from_utf8_lossy(&out.stdout));
        assert!(
            out.status.success(),
            "{:?}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    let (d, e) = crate::tx::tests::db_with_cap(CAP);
    let dir = files_dir(&d, "x");
    let input = |items: usize, records: usize| {
        use std::io::Write as _;
        let mut f = std::io::BufWriter::new(std::fs::File::create(dir.join("in")).unwrap());
        // Text where a list would not fit: each item is charged.
        let (ty, row) = match items {
            0 => ("", "x".repeat(1_000)),
            n => (":int[]", format!("{}0", "0;".repeat(n - 1))),
        };
        writeln!(f, ":ID,x{ty}").unwrap();
        for i in 0..records {
            writeln!(f, "{i},{row}").unwrap();
        }
        f.into_inner().unwrap();
    };
    let run = |report: &str| {
        let mut req = ImportRequest::csv(
            "/public/lpg",
            &dir,
            vec![InputFile::new("in")],
            vec![],
            report,
        );
        req.mode = ImportMode::FastLoad;
        req.workers = std::num::NonZeroUsize::new(8).unwrap();
        // Restarts `VmHWM` at the resident set now (proc(5), `clear_refs`).
        std::fs::write("/proc/self/clear_refs", "5").unwrap();
        let before = peak_rss();
        let r = import(&e, &req);
        (r, peak_rss() - before)
    };
    input(1_000_000, 24);
    let (r, grew) = run("r1");
    println!("PARALLEL refused: {grew} bytes");
    assert_eq!(r.unwrap_err().code(), "51N72");
    assert!(grew <= CAP + PROCESS, "{grew} bytes, refused");
    assert_eq!(size(&e), (0, 0));
    // Records that fit are read by all the workers.
    input(0, 20_000);
    let (r, grew) = run("r2");
    println!("PARALLEL read: {grew} bytes");
    assert_eq!(r.unwrap().nodes, 20_000);
    assert!(grew <= CAP + PROCESS, "{grew} bytes, read");
}

// ---------------------------------------------------------------------------
// rmp #387: the work of a long record.

/// The CPU time of this thread during `f`, in nanoseconds (proc(5),
/// `schedstat`).
fn cpu(f: impl FnOnce()) -> u64 {
    let now = || -> u64 {
        // The scheduler's clock is brought up to date by a yield.
        std::thread::yield_now();
        let s = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap();
        s.split_whitespace().next().unwrap().parse().unwrap()
    };
    let before = now();
    f();
    now() - before
}

/// A step of a record of the given number of properties: its CPU time.
type Step<'a> = Box<dyn Fn(usize) -> u64 + 'a>;

/// rmp #387: 8 times the properties take about 8 times the work, not 64, in
/// each step that looks for two of one name: the resolution of a record,
/// the decoding of a GraphML element with a default, and a record's lexical
/// form.
#[test]
fn the_work_of_a_long_record_is_linear() {
    const N: usize = 10_000;
    let (_d, e) = crate::tx::tests::db_with_cap(256 << 20);
    let names: Vec<(TokenKind, String)> = (0..8 * N)
        .map(|i| (TokenKind::PropertyKey, format!("p{i}")))
        .collect();
    e.create_tokens(&names).unwrap();
    let steps: [(&str, Step<'_>); 3] = [
        (
            "resolve",
            Box::new(|n| {
                let props: Vec<(String, Value)> = names[..n]
                    .iter()
                    .map(|(_, name)| (name.clone(), Value::Int(1)))
                    .collect();
                cpu(|| {
                    let mut t = Tokens::new(&e);
                    let r = resolve(&mut t, TokenKind::Label, &[], &props);
                    assert_eq!(r.ok().unwrap().props.len(), n);
                })
            }),
        ),
        (
            "GraphML",
            Box::new(|n| {
                let keys: String = (0..n)
                    .map(|i| format!("<key id=\"k{i}\" attr.name=\"p{i}\"/>"))
                    .collect();
                let data: String = (0..n).map(|i| format!("<data key=\"k{i}\"/>")).collect();
                let text = format!(
                    "<graphml>{keys}<key id=\"d\" attr.name=\"d\"><default>1</default></key>\
                     <node>{data}</node></graphml>"
                );
                cpu(|| assert_eq!(super::super::graphml::read_all(text.as_bytes()), 1))
            }),
        ),
        (
            "record text",
            Box::new(|n| {
                let fields: Vec<String> = (0..n).map(|i| format!("p{i}: 1")).collect();
                let text = format!("RECORD {{{}}}", fields.join(", "));
                let t = crate::types::lexical::TypeName::Record;
                cpu(|| assert!(crate::types::lexical::parse(&t, &text).is_some()))
            }),
        ),
    ];
    for (what, step) in steps {
        step(N);
        let (one, eight) = (step(N), step(8 * N));
        println!("LINEAR {what}: {one} ns, 8 times: {eight} ns");
        assert!(eight < 32 * one, "{what}: {one} ns, then {eight} ns");
    }
    let t = crate::types::lexical::TypeName::Record;
    for text in ["RECORD {a: 1, b: 2, a: 3}", "RECORD {a: 1, a: 1}"] {
        assert!(crate::types::lexical::parse(&t, text).is_none(), "{text}");
    }
}

/// rmp #387: of several values of one property the resolution keeps the
/// last. In GraphML a value of the element stands before the default of
/// another key of the same name, and new names keep their order.
#[test]
fn the_last_value_of_a_property_stays() {
    let (_d, e) = crate::tx::tests::db();
    let props: Vec<(String, Value)> = [("a", 1), ("b", 2), ("a", 3), ("c", 4), ("b", 5), ("a", 6)]
        .map(|(n, v)| (n.to_owned(), Value::Int(v)))
        .to_vec();
    let r = resolve(&mut Tokens::new(&e), TokenKind::Label, &[], &props);
    let got: Vec<(String, Value)> = r
        .ok()
        .unwrap()
        .props
        .into_iter()
        .map(|(k, v)| (e.token_name(k).unwrap().1, v))
        .collect();
    let want = [("a", 6), ("b", 5), ("c", 4)].map(|(n, v)| (n.to_owned(), Value::Int(v)));
    assert_eq!(got, want);

    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    let text = "<graphml><key id=\"1\" attr.name=\"a\" attr.type=\"int\"/>\
                <key id=\"2\" attr.name=\"b\" attr.type=\"int\"><default>9</default></key>\
                <key id=\"3\" attr.name=\"a\" attr.type=\"int\"><default>8</default></key>\
                <key id=\"4\" attr.name=\"c\" attr.type=\"int\"><default>7</default></key>\
                <graph><node id=\"n\"><data key=\"2\">2</data>\
                <data key=\"1\">3</data></node></graph></graphml>";
    let mut req = write_input(&dir, Format::GraphMl, text.as_bytes(), ImportMode::FastLoad);
    req.on_invalid = OnInvalid::Abort;
    import(&e, &req).unwrap();
    assert_eq!(
        rows(&e, "MATCH (n) RETURN n.a AS a, n.b AS b, n.c AS c"),
        [[Value::Int(3), Value::Int(2), Value::Int(7)]]
    );
    let names: Vec<String> = e
        .core()
        .catalog
        .tokens
        .all()
        .into_iter()
        .map(|t| t.2)
        .collect();
    assert_eq!(names, ["b", "a", "c"]);
}

/// rmp #387: a stop of the import is seen inside a long record, by the
/// resolution of its properties and by the GraphML reader, and is never
/// reported as the record's own fault.
#[test]
fn a_stop_is_seen_inside_a_long_record() {
    let (d, e) = crate::tx::tests::db();
    let status = crate::sync::Arc::new(Status::new(e.core().mvcc.locks.clone()));
    let stopped = e.share().with_status(status.clone());
    assert!(status.stop(Reason::Cancelled));
    let mut tokens = Tokens::new(&stopped);
    let props = |n: usize| vec![("a".to_owned(), Value::Int(1)); n];
    let label = TokenKind::Label;
    assert!(resolve(&mut tokens, label, &[], &props(10)).is_ok());
    let (err, fatal) = resolve(&mut tokens, label, &[], &props(5_000))
        .err()
        .unwrap();
    assert_eq!((err.code(), fatal), ("25N14", true));

    let dir = files_dir(&d, "x");
    let each = |f: &dyn Fn(u32) -> String| (0..10_000).map(f).collect::<String>();
    let text = format!(
        "<graphml>{}<node>{}</node></graphml>",
        each(&|i| format!("<key id=\"{i}\" attr.name=\"p{i}\"/>")),
        each(&|i| format!("<data key=\"{i}\"/>"))
    );
    std::fs::write(dir.join("in"), text).unwrap();
    let pool = &e.core().pool;
    let calls = std::cell::Cell::new(0);
    // Stops at its `last`th call.
    let read = |last: usize| {
        calls.set(0);
        let check = || {
            calls.set(calls.get() + 1);
            if calls.get() >= last {
                return Err(Reason::Cancelled.error());
            }
            Ok(())
        };
        let storage = crate::storage::FsStorage;
        let file = InputFile::new("in");
        let mut input = super::super::graphml::Input::new(&storage, &dir, &file, pool, &check);
        let mut given = 0;
        let r = input.nodes(&mut |_| {
            given += 1;
            Ok(())
        });
        (r.err().map(|e| e.code().to_owned()), given)
    };
    assert_eq!(read(usize::MAX), (None, 1));
    let all = calls.get();
    assert!(all >= 2 * (10_000 / 1_024), "{all} checks");
    for last in 1..=all {
        assert_eq!(read(last), (Some("25N14".to_owned()), 0), "check {last}");
    }
}

// ---------------------------------------------------------------------------
// rmp #399: the expansion of GraphML defaults.

/// A document of `nodes` empty nodes under one default of `len` bytes.
fn defaults(len: usize, nodes: usize) -> String {
    let nodes: String = (0..nodes).map(|i| format!("<node id=\"n{i}\"/>")).collect();
    format!(
        "<graphml><key id=\"d\" for=\"node\" attr.name=\"x\"><default>{}</default></key>\
         <graph>{nodes}</graph></graphml>",
        "x".repeat(len)
    )
}

/// rmp #399: a 128 KiB document whose default stands for 60 MB of data is
/// refused with 22N05 whatever the invalid-record option, before the
/// database grows with it; one that expands past the threshold but less
/// than 100 times, and one that expands more but stays small, import whole.
#[test]
fn graphml_defaults_expand_a_document_at_most_100_times() {
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    // The audit's file had 10 000 nodes; 500 show the same without filling
    // the disk of a build that accepts them.
    let bomb = defaults(120 << 10, 500);
    refused(
        &e,
        &dir,
        Format::GraphMl,
        bomb.as_bytes(),
        "22N05",
        "defaults",
    );
    let mut req = write_input(
        &dir,
        Format::GraphMl,
        bomb.as_bytes(),
        ImportMode::Transactional,
    );
    req.on_invalid = OnInvalid::Skip;
    assert_eq!(import(&e, &req).unwrap_err().code(), "22N05");
    // Many small defaults count too: their elements are bytes as well.
    let keys: String = (0..1_000)
        .map(|i| format!("<key id=\"{i}\" attr.name=\"p{i}\"><default/></key>"))
        .collect();
    let many = format!("<graphml>{keys}{}</graphml>", "<node/>".repeat(5_000));
    refused(
        &e,
        &dir,
        Format::GraphMl,
        many.as_bytes(),
        "22N05",
        "many defaults",
    );

    for (len, nodes) in [
        // 20 MB from 0.4 MB: past 8 MiB, 50 times.
        (1_000, 20_000),
        // 7 MB from 50 KB: 140 times, below 8 MiB.
        (7_000, 1_000),
    ] {
        let (d, e) = crate::tx::tests::db_with_cap(64 << 20);
        let dir = files_dir(&d, "x");
        let text = defaults(len, nodes);
        let req = write_input(&dir, Format::GraphMl, text.as_bytes(), ImportMode::FastLoad);
        let s = import(&e, &req).unwrap();
        assert_eq!((s.nodes, s.invalid), (nodes as u64, 0));
        let r = rows(
            &e,
            "MATCH (n) RETURN min(n.x) AS a, max(n.x) AS b, count(*) AS c",
        );
        let x = Value::string(&"x".repeat(len));
        assert_eq!(r, [[x.clone(), x, Value::Int(nodes as i64)]]);
    }
}

// ---------------------------------------------------------------------------
// rmp #400: the commits of new names.

/// rmp #400: 20 000 new property names take at most one WAL sync per 1 024
/// names or records, in one record or one per record, in both modes, when
/// the import then fails; and the names stay, as TS-26 states.
#[test]
fn new_names_take_one_commit_per_import_batch() {
    const NAMES: usize = 20_000;
    let one = {
        let props: Vec<String> = (0..NAMES).map(|i| format!("\"p{i}\":1")).collect();
        format!(
            "{{\"type\":\"node\",\"id\":\"1\",\"properties\":{{{}}}}}\nnot JSON\n",
            props.join(",")
        )
    };
    let each: String = (0..NAMES)
        .map(|i| format!("{{\"type\":\"node\",\"id\":\"{i}\",\"properties\":{{\"p{i}\":{i}}}}}\n"))
        .chain(["not JSON\n".to_owned()])
        .collect();
    for mode in MODES {
        for (text, what) in [(&one, "one record"), (&each, "one name per record")] {
            let d = crate::test_support::graph_dir();
            let fault = std::sync::Arc::new(FaultStorage::new(Box::new(crate::storage::FsStorage)));
            fault.skip_device_sync();
            let e = Engine::create_tuned(
                d.path(),
                fault.clone(),
                64 << 20,
                OWNER,
                std::sync::Arc::new(crate::obs::recording::RecordingSink::default()),
                crate::storage::engine::Tuning::default(),
            )
            .unwrap();
            let dir = files_dir(&d, "x");
            let req = write_input(&dir, Format::JsonLines, text.as_bytes(), mode);
            let before = fault.count(Kind::SyncData);
            let err = import(&e, &req).unwrap_err();
            assert_eq!(err.code(), "22N05");
            let syncs = fault.count(Kind::SyncData) - before;
            println!("NAMES {what} {mode:?}: {syncs} syncs");
            // Beside the names' commits: the report, and the fast load's
            // own interlocks and checkpoints.
            let batches = NAMES.div_ceil(TOKEN_BATCH) as u64;
            assert!(syncs <= batches + 10, "{what} {mode:?}: {syncs} syncs");
            for i in [0, 1, NAMES - 1] {
                let id = e.token_id(TokenKind::PropertyKey, &format!("p{i}"));
                assert!(id.is_some(), "{what} {mode:?}: p{i}");
            }
            assert_eq!(size(&e), (0, 0));
            assert_intact(&e, what);
        }
    }
}

lpg_test! {
    /// rmp #400: sessions that create overlapping names at once, by batch
    /// and one at a time, agree on one identifier per name, before and
    /// after a reopen.
    fn concurrent_creators_of_the_same_names_agree_on_their_tokens(ctx) {
        let (d, e) = crate::tx::tests::db();
        let lists: Vec<Vec<(TokenKind, String)>> = (0..6)
            .map(|_| {
                (0..600)
                    .map(|_| {
                        let kind = [TokenKind::Label, TokenKind::EdgeType, TokenKind::PropertyKey]
                            [ctx.rng().random_range(0..3)];
                        (kind, format!("n{}", ctx.rng().random_range(0..400)))
                    })
                    .collect()
            })
            .collect();
        let seen: Vec<Vec<u64>> = std::thread::scope(|s| {
            let hs: Vec<_> = lists
                .iter()
                .enumerate()
                .map(|(i, list)| {
                    let e = &e;
                    s.spawn(move || {
                        if i % 3 != 0 {
                            e.create_tokens(list).unwrap();
                        }
                        list.iter().map(|(k, n)| e.token(*k, n).unwrap()).collect()
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let check = |e: &Engine| {
            let mut ids = std::collections::HashMap::new();
            for (list, seen) in lists.iter().zip(&seen) {
                for (name, id) in list.iter().zip(seen) {
                    assert_eq!(*ids.entry(name).or_insert(*id), *id, "{name:?}");
                    assert_eq!(e.token_id(name.0, &name.1), Some(*id));
                    assert_eq!(e.token_name(*id).as_ref(), Some(name));
                }
            }
            let distinct: std::collections::HashSet<u64> = ids.values().copied().collect();
            assert_eq!(distinct.len(), ids.len());
            assert_eq!(e.core().catalog.tokens.len(), ids.len());
        };
        check(&e);
        assert_intact(&e, "after the creators");
        drop(e);
        check(&crate::tx::tests::reopen(d.path()));
    }
}

/// rmp #400: a batch keeps the input's order: names get their identifiers
/// in the order the records name them, invalid records are reported among
/// valid ones in file order, and a name too long for a token is still that
/// record's own fault.
#[test]
fn a_batch_of_new_names_keeps_the_order_of_its_records() {
    let long = "n".repeat(MAX_NAME + 1);
    let text = format!(
        "{{\"type\":\"node\",\"id\":\"1\",\"labels\":[\"L2\",\"L1\"],\"properties\":{{\"b\":1,\"a\":1}}}}\n\
         nonsense\n\
         {{\"type\":\"node\",\"id\":\"2\",\"properties\":{{\"{long}\":1}}}}\n\
         {{\"type\":\"node\",\"id\":\"1\",\"properties\":{{\"c\":1}}}}\n\
         {{\"type\":\"node\",\"id\":\"3\",\"labels\":[\"L1\",\"L3\"]}}\n\
         {{\"type\":\"relationship\",\"id\":\"4\",\"label\":\"T\",\"start\":{{\"id\":\"1\"}},\"end\":{{\"id\":\"3\"}}}}\n"
    );
    for mode in MODES {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        let mut req = write_input(&dir, Format::JsonLines, text.as_bytes(), mode);
        req.on_invalid = OnInvalid::Skip;
        let s = import(&e, &req).unwrap();
        assert_eq!((s.nodes, s.edges, s.invalid), (2, 1, 3), "{mode:?}");
        let mut lines: Vec<(u64, String)> = report_lines(&dir, "r")
            .iter()
            .map(|l| {
                (
                    l["record"].as_u64().unwrap(),
                    l["gqlstatus"].as_str().unwrap().into(),
                )
            })
            .collect();
        if mode == ImportMode::FastLoad {
            // It finds duplicates after the whole pass.
            lines.sort();
        }
        let want = [
            (2, "22N05".into()),
            (3, "22N11".into()),
            (4, "22N05".into()),
        ];
        assert_eq!(lines, want, "{mode:?}");
        let names: Vec<String> = e
            .core()
            .catalog
            .tokens
            .all()
            .into_iter()
            .map(|t| t.2)
            .collect();
        assert_eq!(names, ["L2", "L1", "a", "b", "c", "L3", "T"], "{mode:?}");
        assert_intact(&e, "ordered batch");
    }
}

// ---------------------------------------------------------------------------
// rmp #398: a dump whose checksums hold and whose catalog does not.

/// The database whose dump is mutated: two graph types, a typed and an
/// open graph and the default graph, of an inline type, with data, an index
/// and constraints.
fn dump_to_mutate() -> Vec<u8> {
    let (d, e) = crate::tx::tests::db();
    for q in [
        "CREATE GRAPH TYPE /public/gt {(a:A {x INT}), (b:B {s STRING, y FLOAT}), \
         (a)-[:K {w INT}]->(b)}",
        "CREATE GRAPH TYPE /public/other {(c:C {z BOOL})}",
        "CREATE GRAPH /public/tg TYPED /public/gt",
        "CREATE GRAPH /public/og ANY",
        "CREATE OR REPLACE GRAPH /public/lpg {(p:P {id INT, s STRING}), (p)-[:R {w INT}]->(p)}",
        "USE /public/tg INSERT (:A {x:1})-[:K {w:3}]->(:B {s:'t'})",
        "USE /public/og INSERT (:P {id:1})",
        "USE /public/lpg INSERT (:P {id:1,s:'a'})-[:R {w:1}]->(:P {id:2,s:'b'})",
    ] {
        rows(&e, q);
    }
    // Created again: it is no longer the graph of `DEFAULT_GRAPH_ID`.
    let lpg = crate::ops::bulk::import::graph_at(&e, "/public/lpg")
        .unwrap()
        .0;
    let token = |k, n: &str| e.token(k, n).unwrap();
    let (p, r) = (
        token(TokenKind::Label, "P"),
        token(TokenKind::EdgeType, "R"),
    );
    let id = token(TokenKind::PropertyKey, "id");
    let s = token(TokenKind::PropertyKey, "s");
    let w = token(TokenKind::PropertyKey, "w");
    let og = crate::ops::bulk::import::graph_at(&e, "/public/og")
        .unwrap()
        .0;
    let ix = e
        .create_index(lpg, SchemaKind::Range, Entity::Node, p, &[s, id])
        .unwrap();
    e.wait_index(ix).unwrap();
    for (graph, kind, entity, t, prop) in [
        (lpg, SchemaKind::Unique, Entity::Node, p, id),
        (lpg, SchemaKind::Exists, Entity::Edge, r, w),
        (og, SchemaKind::NodeKey, Entity::Node, p, id),
    ] {
        e.create_constraint(graph, kind, entity, t, &[prop])
            .unwrap();
    }
    let dir = files_dir(&d, "x");
    export::stored(&e, Stored::Database, Format::Dump, &dir, &["db"], &allow).unwrap();
    std::fs::read(dir.join("db")).unwrap()
}

/// The start and payload length of each block of dump `b`.
fn blocks_of(b: &[u8]) -> Vec<(usize, usize)> {
    let mut at = 21;
    let mut out = Vec::new();
    while at < b.len() {
        let n = u32::from_le_bytes(b[at + 1..at + 5].try_into().unwrap()) as usize;
        out.push((at, n));
        at += 9 + n;
    }
    out
}

/// Dump `good` with the catalog `c` and the definitions `defs`.
pub(super) fn with_catalog(good: &[u8], c: &DumpCatalog, defs: &[SchemaDef]) -> Vec<u8> {
    let mut b = Vec::new();
    DumpWriter::new(&mut b, Scope::Database, c)
        .unwrap()
        .finish(defs)
        .unwrap();
    let (old, new) = (blocks_of(good), blocks_of(&b));
    let block = |b: &[u8], (at, n): (usize, usize)| b[at..at + 9 + n].to_vec();
    let mut out = b[..21].to_vec();
    out.extend(block(&b, new[0]));
    for (at, n) in &old[1..old.len() - 2] {
        out.extend(block(good, (*at, *n)));
    }
    out.extend(block(&b, new[1]));
    out.extend(block(good, old[old.len() - 1]));
    out
}

/// One of `v`, drawn from `rng`.
fn pick<T: Clone>(rng: &mut impl rand::Rng, v: &[T]) -> T {
    v[rng.random_range(0..v.len())].clone()
}

/// Dump `good` with one or two changes, its checksums right: random bytes
/// of a graph type, of the catalog block or of the definitions block, a
/// reference to another object, token, kind or definition, a name at or
/// past the longest, a deep chain of directories, or a second object of one
/// path.
fn mutate(good: &[u8], d: &Dump<'_>, rng: &mut impl rand::Rng) -> Vec<u8> {
    let mut c = d.catalog.clone();
    let mut defs = d.definitions.clone();
    let byte = |b: &mut Vec<u8>, rng: &mut dyn rand::Rng| {
        let i = rng.random_range(0..b.len());
        b[i] = match rng.random_range(0..4) {
            0 => b[i].wrapping_add(1),
            1 => b[i].wrapping_sub(1),
            2 => 0,
            _ => rng.random(),
        };
    };
    let kind = rng.random_range(0..5);
    if kind == 0 {
        // Bytes of the catalog or the definitions block.
        let mut b = good.to_vec();
        let all = blocks_of(good);
        let (at, n) = pick(rng, &[all[0], all[all.len() - 2]]);
        let mut p = b[at + 5..at + 5 + n].to_vec();
        for _ in 0..rng.random_range(1..3) {
            byte(&mut p, rng);
        }
        b[at + 5..at + 5 + n].copy_from_slice(&p);
        let crc = crc32c::crc32c(&b[at..at + 5 + n]);
        b[at + 5 + n..at + 9 + n].copy_from_slice(&crc.to_le_bytes());
        return b;
    }
    let ids: Vec<u64> = c.objects.iter().map(|o| o.id).chain([0, 999]).collect();
    let tokens: Vec<u64> = c.tokens.iter().map(|t| t.0).chain([0, 999]).collect();
    let def_ids: Vec<u64> = defs.iter().map(|d| d.id).chain([0, 999]).collect();
    for _ in 0..rng.random_range(1..3) {
        let i = rng.random_range(0..c.objects.len());
        let j = rng.random_range(0..defs.len());
        match (kind, rng.random_range(0..6)) {
            // Bytes of an encoded graph type.
            (1, _) => {
                let types: Vec<usize> = (0..c.objects.len())
                    .filter(|&i| !c.objects[i].definition.is_empty())
                    .collect();
                byte(&mut c.objects[pick(rng, &types)].definition, rng);
            }
            // An object's references.
            (2, 0) => c.objects[i].id = pick(rng, &ids),
            (2, 1) => c.objects[i].parent = pick(rng, &ids),
            (2, 2) => {
                c.objects[i].kind = pick(
                    rng,
                    &[
                        ObjectKind::Directory,
                        ObjectKind::Schema,
                        ObjectKind::GraphType,
                        ObjectKind::Graph,
                    ],
                );
            }
            (2, 3) => c.objects[i].name = pick(rng, &["", "lpg", "public", "gt", "new"]).into(),
            (2, _) => {
                let graphs: Vec<usize> = (0..c.objects.len())
                    .filter(|&i| c.objects[i].kind == ObjectKind::Graph)
                    .collect();
                if !graphs.is_empty() {
                    c.objects[pick(rng, &graphs)].graph_type = pick(rng, &ids);
                }
            }
            // A long name.
            (4, 0 | 1) => {
                let len = pick(rng, &[MAX_NAME, MAX_NAME + 1, 1 << 20]);
                c.objects[i].name = "n".repeat(len);
            }
            // A chain of directories, in either order, from the root or in
            // a cycle.
            (4, 2 | 3) => {
                let n: u64 = pick(rng, &[1, 10, 300]);
                let from = pick(rng, &[0, 0, 1_000 + n - 1]);
                let mut chain: Vec<dump::DumpObject> = (0..n)
                    .map(|k| dump::DumpObject {
                        id: 1_000 + k,
                        parent: if k == 0 { from } else { 999 + k },
                        kind: ObjectKind::Directory,
                        name: format!("d{k}"),
                        graph_type: 0,
                        definition: Vec::new(),
                    })
                    .collect();
                if rng.random_bool(0.5) {
                    chain.reverse();
                }
                c.objects.extend(chain);
            }
            // Two objects of one path.
            (4, _) => {
                let mut o = c.objects[i].clone();
                o.id = 2_000 + c.objects.len() as u64;
                c.objects.push(o);
            }
            // A definition's.
            (_, 0) => defs[j].graph = pick(rng, &ids),
            (_, 1) => defs[j].token = pick(rng, &tokens),
            (_, 2) => defs[j].props = vec![pick(rng, &tokens); rng.random_range(0..3)],
            (_, 3) => defs[j].link = pick(rng, &def_ids),
            (_, 4) => defs[j].id = pick(rng, &def_ids),
            _ => defs[j].kind = defs[rng.random_range(0..defs.len())].kind.clone(),
        }
    }
    with_catalog(good, &c, &defs)
}

/// Fails unless every graph of `e` answers reads and writes: a statement
/// may be refused for its data (a constraint, a type rule), never for the
/// state of the database.
fn assert_usable(e: &Engine, what: &str) {
    let graphs: Vec<String> = {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let public = tx.children(DEFAULT_SCHEMA_ID).unwrap();
        tx.abort();
        public
            .iter()
            .filter(|o| o.kind == ObjectKind::Graph)
            .map(|o| o.name.to_string())
            .collect()
    };
    for g in graphs {
        for q in [
            "MATCH (n) RETURN n",
            "MATCH (a)-[e]->(b) RETURN a, e, b",
            "MATCH (n:P) WHERE n.id = 1 RETURN n.s AS s",
            "INSERT (:A {x:9})",
            "INSERT (:P {id:77,s:'z'})-[:R {w:2}]->(:P {id:78})",
        ] {
            let q = format!("USE /public/`{}` {q}", g.replace('`', "``"));
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let r = match rows_in(&mut tx, &q, &Params::new()) {
                Ok(_) => tx.commit().map_err(Error::from),
                Err(err) => {
                    tx.abort();
                    Err(err)
                }
            };
            if let Err(err) = r {
                assert!(
                    ["22N77", "22N78", "22N79", "22N80", "G2000"].contains(&err.code()),
                    "{what}: {q}: {err}"
                );
            }
        }
    }
    assert_intact(e, what);
}

/// Fails unless the catalog of `e` holds exactly the objects of dump `b`,
/// at their paths, with their graph types.
fn assert_catalog_of(e: &Engine, b: &[u8], what: &str) {
    let file = Memory(b.to_vec());
    let d = verify(&file, "want", None, &|| Ok(())).unwrap();
    let placement = d.check_catalog().unwrap();
    let paths: std::collections::HashMap<u64, &str> = placement
        .objects
        .iter()
        .map(|p| (p.object.id, p.path.as_str()))
        .collect();
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    for p in &placement.objects {
        let names: Vec<&str> = p.path[1..].split('/').collect();
        let o = tx.resolve(&names).unwrap();
        let o = o.unwrap_or_else(|| panic!("{what}: no {}", p.path));
        assert_eq!(o.kind, p.object.kind, "{what}: {}", p.path);
        match o.definition {
            Definition::GraphType(b) => assert_eq!(b, p.object.definition, "{what}: {}", p.path),
            Definition::Graph(g) => {
                let t = (g.graph_type != 0).then(|| {
                    let names = tx.path(g.graph_type).unwrap().unwrap();
                    format!("/{}", names.join("/"))
                });
                let want = paths.get(&p.object.graph_type).copied();
                assert_eq!(t.as_deref(), want, "{what}: the type of {}", p.path);
            }
            Definition::None => {}
        }
    }
    tx.abort();
    assert_eq!(
        e.core().catalog.objects().len(),
        placement.objects.len(),
        "{what}: objects"
    );
}

lpg_test! {
    /// rmp #398: 1 000 dumps with valid checksums and a changed graph type,
    /// object, definition or catalog byte each end in a refused import that
    /// leaves the database as it was, or in exactly the dump's catalog,
    /// graph types included, and graphs whose reads and inserts work.
    fn a_mutated_dump_is_refused_or_gives_working_graphs(ctx) {
        let good = dump_to_mutate();
        let file = Memory(good.clone());
        let d = verify(&file, "good", None, &|| Ok(())).unwrap();
        d.check_catalog().unwrap();
        let mut rng = ctx.stream("mutations");
        let (mut refused, mut accepted) = (0, 0);
        let mut target = None;
        for i in 0..1_000 {
            // The first is the dump itself.
            let b = if i == 0 { good.clone() } else { mutate(&good, &d, &mut rng) };
            let (dir, e) = target.take().unwrap_or_else(crate::tx::tests::db);
            let files = files_dir(&dir, "x");
            std::fs::write(files.join("m"), &b).unwrap();
            let _ = std::fs::remove_file(files.join("r"));
            let tokens = e.core().catalog.tokens.len();
            let req = ImportRequest::new(Format::Dump, ImportTarget::Database, &files, "m", "r");
            match import(&e, &req) {
                Ok(_) => {
                    accepted += 1;
                    assert_catalog_of(&e, &b, &format!("mutation {i}"));
                    assert_usable(&e, &format!("mutation {i}"));
                }
                Err(err) => {
                    assert_ne!(err.code(), "50N00", "mutation {i}: {err}");
                    assert_ne!(i, 0, "{err}");
                    refused += 1;
                    let objects = e.core().catalog.objects().len();
                    if objects == 2 && tokens == e.core().catalog.tokens.len() {
                        // Nothing changed: the next mutation may use it.
                        target = Some((dir, e));
                    } else {
                        // A graph's records failed after the catalog's
                        // commit (TS-26 Database-scope import).
                        assert_usable(&e, &format!("mutation {i} ({err})"));
                    }
                }
            }
        }
        println!("MUTATIONS refused {refused} accepted {accepted}");
        assert!(refused > 300 && accepted > 10, "{refused} {accepted}");
    }
}

/// A directory of a dump.
fn directory(id: u64, parent: u64, name: String) -> dump::DumpObject {
    dump::DumpObject {
        id,
        parent,
        kind: ObjectKind::Directory,
        name,
        graph_type: 0,
        definition: Vec::new(),
    }
}

/// A database-scope dump of the catalog `objects` without data.
fn dump_of_objects(objects: Vec<dump::DumpObject>) -> Vec<u8> {
    let catalog = DumpCatalog {
        tokens: Vec::new(),
        objects,
    };
    let mut b = Vec::new();
    DumpWriter::new(&mut b, Scope::Database, &catalog)
        .unwrap()
        .finish(&[])
        .unwrap();
    b
}

/// Imports `b`, a database-scope dump, for principal `importer`; the
/// result and the requests asked.
fn import_database(
    e: &Engine,
    dir: &Path,
    b: &[u8],
) -> (Result<ImportSummary, Error>, Vec<Request>) {
    std::fs::write(dir.join("m"), b).unwrap();
    let _ = std::fs::remove_file(dir.join("r"));
    let req = ImportRequest::new(Format::Dump, ImportTarget::Database, dir, "m", "r");
    let asked = std::cell::RefCell::new(Vec::new());
    let r = import::run(e, &req, "importer", None, &|r| {
        asked.borrow_mut().extend_from_slice(r);
        Ok(())
    });
    (r, asked.into_inner())
}

/// A database-scope dump of `graphs` graphs whose blocks take turns: in
/// each of `rounds` rounds every graph gets a block of 2 nodes, then in 2 rounds
/// one of an edge.
fn dump_of_graphs(graphs: u64, rounds: u64) -> Vec<u8> {
    let object = |id, parent, kind, name: &str| dump::DumpObject {
        kind,
        ..directory(id, parent, name.into())
    };
    let mut objects = vec![object(1, 0, ObjectKind::Schema, "s")];
    objects.extend((0..graphs).map(|g| object(10 + g, 1, ObjectKind::Graph, &format!("g{g}"))));
    let catalog = DumpCatalog {
        tokens: vec![(7, TokenKind::EdgeType, "T".into())],
        objects,
    };
    let mut rec = Vec::new();
    record::encode(&[], &[], &mut rec).unwrap();
    let mut b = Vec::new();
    let mut w = DumpWriter::new(&mut b, Scope::Database, &catalog).unwrap();
    for round in 0..rounds {
        for g in 10..10 + graphs {
            w.node(g, 100 * g + 2 * round, &rec).unwrap();
            w.node(g, 100 * g + 2 * round + 1, &rec).unwrap();
        }
    }
    for round in 0..2 {
        for g in 10..10 + graphs {
            let (id, from) = (100 * g + 50 + round, 100 * g);
            w.edge(g, id, (from, from + 1, 7), &rec).unwrap();
        }
    }
    w.finish(&[]).unwrap();
    b
}

/// The identifiers and places of the nodes, then the edges, of graph `g`.
fn records_of(d: &Dump<'_>, g: u64) -> Result<Vec<(u64, Pos)>, Error> {
    let mut out = Vec::new();
    let mut s = d.graph(g);
    s.nodes(&mut |n| {
        let n = n.unwrap();
        out.push((n.id.as_ref().unwrap().parse().unwrap(), n.pos));
        Ok(())
    })?;
    s.edges(&mut |e| {
        let e = e.unwrap();
        out.push((e.id.as_ref().unwrap().parse().unwrap(), e.pos));
        Ok(())
    })?;
    Ok(out)
}

/// rmp #391: the graphs of a dump are read at the cost of the file, not of
/// the file for each graph: every graph of 500, with its blocks spread over
/// the file, gets its own records with their places, and the check and the
/// reads together take at most twice the file's bytes.
#[test]
fn the_graphs_of_a_dump_are_read_without_the_others() {
    use crate::storage::Storage as _;
    const GRAPHS: u64 = 500;
    let dir = crate::test_support::graph_dir();
    let b = dump_of_graphs(GRAPHS, 3);
    std::fs::write(dir.path().join("m"), &b).unwrap();
    let fault = FaultStorage::new(Box::new(crate::storage::FsStorage));
    let file = fault.open(&dir.path().join("m")).unwrap();
    let before = fault.count(Kind::ReadAt);
    let d = verify(&*file, "m", None, &|| Ok(())).unwrap();
    let checked = fault.count(Kind::ReadAt) - before;
    d.check_catalog().unwrap();
    for g in 0..GRAPHS {
        let id = 100 * (10 + g);
        // Block 1 is the catalog.
        let block = |round: u64| 2 + round * GRAPHS + g;
        let nodes = (0..6).map(|n| (id + n, Pos::Dump(block(n / 2), 1 + n % 2)));
        let edges = (0..2).map(|e| (id + 50 + e, Pos::Dump(block(3 + e), 1)));
        let want: Vec<(u64, Pos)> = nodes.chain(edges).collect();
        assert_eq!(records_of(&d, 10 + g).unwrap(), want, "graph {g}");
    }
    assert_eq!(records_of(&d, 9).unwrap(), [], "a graph without blocks");
    let calls = fault.count(Kind::ReadAt) - before;
    let bytes = fault.bytes(Kind::ReadAt, "m");
    println!("DUMP {} bytes, read {bytes} in {calls} calls", b.len());
    assert!(bytes <= 2 * b.len() as u64, "{bytes} bytes read");
    assert!(calls <= 2 * checked, "{calls} calls, {checked} to check it");
}

/// rmp #391: a stop ends the reading of a dump at the next block, in its
/// check and while its graphs are read, with 25N14 and never as a record's
/// fault. The memory of the places of the blocks is charged.
#[test]
fn a_stop_ends_the_reading_of_a_dump_at_the_next_block() {
    const GRAPHS: u64 = 20;
    // Catalog, 5 rounds of a block per graph, definitions, trailer.
    const BLOCKS: u64 = 3 + 5 * GRAPHS;
    let (_d, e) = crate::tx::tests::db();
    let file = Memory(dump_of_graphs(GRAPHS, 3));
    let calls = std::cell::Cell::new(0);
    // Stops at its `last`th call; the graphs read whole before.
    let read = |last: u64| -> Result<u64, Error> {
        calls.set(0);
        let check = || {
            calls.set(calls.get() + 1);
            if calls.get() >= last {
                return Err(Reason::Cancelled.error());
            }
            Ok(())
        };
        let d = verify(&file, "m", Some(&e.core().pool), &check)?;
        for g in 0..GRAPHS {
            assert_eq!(records_of(&d, 10 + g)?.len(), 8);
        }
        Ok(GRAPHS)
    };
    let used = e.accountant().used();
    assert_eq!(read(u64::MAX).unwrap(), GRAPHS);
    let all = calls.get();
    assert_eq!(all, BLOCKS + 5 * GRAPHS, "a check for each block read");
    for last in 1..=all {
        assert_eq!(read(last).unwrap_err().code(), "25N14", "check {last}");
        assert_eq!(calls.get(), last, "read on after the stop");
    }
    assert_eq!(e.accountant().used(), used, "a charge was kept");

    // Two graphs take turns: each of the 40 000 node blocks is a run.
    let many = Memory(dump_of_graphs(2, 20_000));
    let before = e.accountant().used();
    let mut d = None;
    let (held, charged) = heap(&e, || {
        d = Some(verify(&many, "m", Some(&e.core().pool), &|| Ok(())).unwrap());
    });
    println!("RUNS heap {held} charged {charged}");
    // The catalog of two graphs takes a few KiB.
    let kept = e.accountant().used() - before;
    assert!(kept >= 40_000 * 40, "{kept} bytes charged for the runs");
    assert!(
        held <= charged + (64 << 10),
        "heap {held}, charged {charged}"
    );
}

/// rmp #398: names and paths are checked, and the paths charged, before a
/// path is built or the authoriser asked. A directory with a name of 1 MB
/// and 10 000 children, a dump of about 1 MB, took about 10 GB. A chain
/// whose paths the cap cannot hold is refused with 51N72; a shorter one is
/// imported.
#[test]
fn long_names_and_deep_chains_stay_within_the_cap() {
    let (d, e) = crate::tx::tests::db_with_cap(CAP);
    let dir = files_dir(&d, "x");
    let mut long = vec![directory(1, 0, "n".repeat(1 << 20))];
    long.extend((2..10_002).map(|i| directory(i, 1, format!("{i}"))));
    let chain = |n: u64, len: usize| -> Vec<dump::DumpObject> {
        // The deepest first.
        (1..=n)
            .rev()
            .map(|i| directory(i, i - 1, format!("{i:0len$}")))
            .collect()
    };
    for (objects, code, what) in [
        (long, "22N05", "a long name"),
        (chain(20_000, 900), "51N72", "a deep chain"),
    ] {
        let b = dump_of_objects(objects);
        let mut result = None;
        let (held, _) = heap(&e, || result = Some(import_database(&e, &dir, &b)));
        let (r, asked) = result.unwrap();
        assert_eq!(r.unwrap_err().code(), code, "{what}");
        assert!(asked.is_empty(), "{what}: asked");
        assert!(held <= CAP + ALLOWANCE, "{what}: {held} bytes of heap");
        assert_eq!(e.core().catalog.objects().len(), 2, "{what}");
    }
    let b = dump_of_objects(chain(200, 100));
    import_database(&e, &dir, &b).0.unwrap();
    assert_catalog_of(&e, &b, "a chain");
    assert_intact(&e, "a chain");
}

/// rmp #380, #394: a dump whose catalog has a name with a `/`, by which two
/// objects can have one path, is refused before anything is asked.
#[test]
fn a_dump_with_a_slash_in_a_name_is_refused() {
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    for name in ["a/b", "/", "a/"] {
        let b = dump_of_objects(vec![directory(1, 0, name.to_owned())]);
        let (r, asked) = import_database(&e, &dir, &b);
        assert_eq!(r.unwrap_err().code(), "22N05", "{name}");
        assert!(asked.is_empty(), "{name}: {asked:?}");
        assert_eq!(e.core().catalog.objects().len(), 2, "{name}");
    }
}

/// rmp #398: a database import gives the default graph the graph type it
/// has in the dump, inline or named, and drops the default graph and the
/// default schema that the source had dropped. Sessions still find the
/// default graph; a write that its type refuses fails; the drop and the
/// creation are asked of the authoriser as those of `CREATE OR REPLACE
/// GRAPH` are.
#[test]
fn a_database_import_keeps_the_state_of_the_default_objects() {
    let object = |p: &str| Object::Catalog(p.to_owned());
    let owned = |a, p: &str| (a, object(p), OWNER.to_owned());
    let g = "/public/lpg";
    let drop_graph = owned(Action::DropGraph, g);
    // With the owner of its parent, `/public`.
    let create_graph = owned(Action::CreateGraph, g);
    let drop_schema = owned(Action::DropSchema, "/public");
    let cases: [(&str, &[&str], bool, Vec<Request>); 5] = [
        ("open", &["INSERT (:A {x:1})"], false, vec![]),
        (
            "inline type",
            &[
                "CREATE OR REPLACE GRAPH /public/lpg {(a:A {x INT})}",
                "USE /public/lpg INSERT (:A {x:1})",
            ],
            true,
            vec![drop_graph.clone(), create_graph.clone()],
        ),
        (
            "named type",
            &[
                "CREATE GRAPH TYPE /public/t {(a:A {x INT})}",
                "CREATE OR REPLACE GRAPH /public/lpg TYPED /public/t",
                "USE /public/lpg INSERT (:A {x:1})",
            ],
            true,
            vec![drop_graph.clone(), create_graph],
        ),
        (
            "no default graph",
            &["CREATE GRAPH /public/g ANY", "DROP GRAPH /public/lpg"],
            false,
            vec![drop_graph.clone()],
        ),
        (
            "no default schema",
            &[
                "CREATE SCHEMA /s",
                "CREATE GRAPH /s/lpg ANY",
                "DROP GRAPH /public/lpg",
                "DROP SCHEMA /public",
            ],
            false,
            vec![drop_graph, drop_schema],
        ),
    ];
    for (what, statements, typed, want) in cases {
        let (sd, src) = crate::tx::tests::db();
        for q in statements {
            rows(&src, q);
        }
        let dir = files_dir(&sd, "x");
        export::stored(&src, Stored::Database, Format::Dump, &dir, &["db"], &allow).unwrap();
        let b = std::fs::read(dir.join("db")).unwrap();
        let (d, e) = crate::tx::tests::db();
        let (r, asked) = import_database(&e, &files_dir(&d, "x"), &b);
        r.unwrap_or_else(|err| panic!("{what}: {err}"));
        let asked: Vec<Request> = asked
            .into_iter()
            .filter(|(a, o, _)| {
                matches!(a, Action::DropGraph | Action::DropSchema)
                    || (*a == Action::CreateGraph && *o == object(g))
            })
            .collect();
        let mut want = want;
        want.sort();
        assert_eq!(asked, want, "{what}");
        let check = |e: &Engine, what: &str| {
            assert_catalog_of(e, &b, what);
            assert_intact(e, what);
            if what.contains("no default") {
                return;
            }
            // A session's home is the graph of `DEFAULT_GRAPH_ID`.
            assert_eq!(
                rows(e, "MATCH (n:A) RETURN n.x AS x"),
                [[Value::Int(1)]],
                "{what}"
            );
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let r = rows_in(&mut tx, "INSERT (:Z)", &Params::new());
            match r {
                Ok(_) => assert!(!typed, "{what}: a node its type refuses"),
                Err(err) => assert!(typed && err.code() == "G2000", "{what}: {err}"),
            }
            tx.abort();
        };
        check(&e, what);
        drop(e);
        check(
            &crate::tx::tests::reopen(d.path()),
            &format!("{what}, open again"),
        );
    }
}

/// rmp #398: a snapshot writer that read the default graph before a
/// database import gave it a type fails; it cannot leave an element that
/// the type refuses.
#[test]
fn a_writer_older_than_the_type_of_the_default_graph_fails() {
    let (sd, src) = crate::tx::tests::db();
    rows(&src, "CREATE OR REPLACE GRAPH /public/lpg {(a:A {x INT})}");
    let dir = files_dir(&sd, "x");
    export::stored(&src, Stored::Database, Format::Dump, &dir, &["db"], &allow).unwrap();
    let b = std::fs::read(dir.join("db")).unwrap();
    let (d, e) = crate::tx::tests::db();
    let mut old = e.begin(Isolation::Snapshot).unwrap();
    assert!(
        rows_in(&mut old, "MATCH (n) RETURN n", &Params::new())
            .unwrap()
            .is_empty()
    );
    import_database(&e, &files_dir(&d, "x"), &b).0.unwrap();
    let r = rows_in(&mut old, "INSERT (:Z)", &Params::new());
    let failed = r.is_err() || old.commit().is_err();
    assert!(failed, "the old writer committed");
    assert_eq!(size(&e), (0, 0));
    assert_intact(&e, "after the old writer");
}

/// rmp #398: each broken reference that the creation of the objects does
/// not notice, and the bytes of a graph type changed, is refused with 22N05
/// before anything changes.
#[test]
fn a_dump_with_a_broken_catalog_is_refused_and_changes_nothing() {
    type Change = fn(&mut DumpCatalog, &mut Vec<SchemaDef>);
    let good = dump_to_mutate();
    let file = Memory(good.clone());
    let d = verify(&file, "good", None, &|| Ok(())).unwrap();
    let cases: [(&str, Change); 15] = [
        ("graph type bytes", |c, _| {
            let t = c.objects.iter_mut().find(|o| o.name == "gt").unwrap();
            *t.definition.last_mut().unwrap() = 0xFF;
        }),
        ("graph type rules", |c, _| {
            // Two node types without labels, which GG23 allows once.
            let t = c.objects.iter_mut().find(|o| o.name == "gt").unwrap();
            t.definition = vec![1, 2, 0, 0, 0, 0, 0];
        }),
        ("the type of a graph is a graph", |c, _| {
            let id = c.objects.iter().find(|o| o.name == "og").unwrap().id;
            let t = c.objects.iter_mut().find(|o| o.name == "tg").unwrap();
            t.graph_type = id;
        }),
        ("a definition on a graph type", |c, defs| {
            defs[0].graph = c.objects.iter().find(|o| o.name == "gt").unwrap().id;
        }),
        ("a definition on a schema", |_, defs| {
            defs[0].graph = DEFAULT_SCHEMA_ID;
        }),
        ("a definition of another kind of token", |_, defs| {
            let i = defs
                .iter()
                .position(|d| d.kind == SchemaKind::Exists)
                .unwrap();
            defs[i].token = defs[i].props[0];
        }),
        ("a constraint without its index", |_, defs| {
            defs.retain(|d| d.kind.is_index() == (d.link == 0));
            defs.iter_mut().for_each(|d| d.link = 0);
        }),
        ("/public is a directory", |c, _| {
            let t = c.objects.iter_mut().find(|o| o.name == "public").unwrap();
            t.kind = ObjectKind::Directory;
        }),
        ("a token defined twice", |c, _| {
            let t = c.tokens[0].clone();
            c.tokens.push(t);
        }),
        ("a second /public/lpg", |c, _| {
            let mut t = c.objects.iter().find(|o| o.name == "lpg").unwrap().clone();
            t.id = 5_000;
            c.objects.push(t);
        }),
        ("a second /public", |c, _| {
            let mut t = c
                .objects
                .iter()
                .find(|o| o.name == "public")
                .unwrap()
                .clone();
            t.id = 5_000;
            c.objects.push(t);
        }),
        ("a name too long", |c, _| {
            let t = c.objects.iter_mut().find(|o| o.name == "og").unwrap();
            t.name = "n".repeat(MAX_NAME + 1);
        }),
        ("no name", |c, _| {
            c.objects.iter_mut().find(|o| o.name == "og").unwrap().name = String::new();
        }),
        ("a cycle of directories", |c, _| {
            for (id, parent) in [(5_000, 5_001), (5_001, 5_000)] {
                c.objects.push(directory(id, parent, format!("d{id}")));
            }
        }),
        ("a parent that does not exist", |c, _| {
            c.objects.push(directory(5_000, 5_001, "d".into()));
        }),
    ];
    let (dir, e) = crate::tx::tests::db();
    let files = files_dir(&dir, "x");
    for (what, change) in cases {
        let (mut c, mut defs) = (d.catalog.clone(), d.definitions.clone());
        change(&mut c, &mut defs);
        std::fs::write(files.join("m"), with_catalog(&good, &c, &defs)).unwrap();
        let _ = std::fs::remove_file(files.join("r"));
        let req = ImportRequest::new(Format::Dump, ImportTarget::Database, &files, "m", "r");
        let err = import(&e, &req).expect_err(what);
        assert_eq!(err.code(), "22N05", "{what}: {err}");
        assert_eq!(e.core().catalog.objects().len(), 2, "{what}");
        assert_eq!(e.core().catalog.tokens.len(), 0, "{what}");
        assert_eq!(e.core().catalog.schema().len(), 2, "{what}");
    }
    assert_usable(&e, "after the refusals");
}

/// The formats whose values are typed texts.
const TEXT_FORMATS: [Format; 3] = [Format::Csv, Format::JsonLines, Format::GraphMl];

/// A file of `format` with one node for each typed text of `values`, its
/// index as `uid` and the text as `v`.
fn typed_texts(format: Format, values: &[(String, String)]) -> String {
    let xml = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('"', "&quot;")
    };
    let mut out = String::new();
    match format {
        Format::Csv => out.push_str(":ID,uid:int,v:lpg:annotated\n"),
        Format::GraphMl => out.push_str(
            "<graphml xmlns=\"http://graphml.graphdrawing.org/xmlns\" \
             xmlns:l=\"https://crates.io/crates/lpg/graphml\">\
             <key id=\"uid\" for=\"node\" attr.name=\"uid\" attr.type=\"long\"/>\
             <key id=\"v\" for=\"node\" attr.name=\"v\" attr.type=\"string\"/><graph>",
        ),
        _ => {}
    }
    for (i, (t, text)) in values.iter().enumerate() {
        out.push_str(&match format {
            Format::Csv => format!("{i},{i},\"{t}:{}\"\n", text.replace('"', "\"\"")),
            Format::JsonLines => {
                serde_json::json!({
                    "type": "node", "id": i.to_string(),
                    "properties": {"uid": i, "v": {"$lpg_type": t, "$value": text}},
                })
                .to_string()
                    + "\n"
            }
            _ => format!(
                "<node id=\"{i}\"><data key=\"uid\">{i}</data>\
                 <data key=\"v\" l:type=\"{}\">{}</data></node>",
                xml(t),
                xml(text)
            ),
        });
    }
    if format == Format::GraphMl {
        out.push_str("</graph></graphml>");
    }
    out
}

/// Imports `values` from each format in both modes, skipping invalid
/// records, and requires of each the value `want` as its annotated text, or
/// no node for `None`.
fn typed_texts_import_as(values: &[(String, String)], want: &[Option<&str>]) {
    use crate::types::lexical::{NoContents, annotated};
    for format in TEXT_FORMATS {
        let text = typed_texts(format, values);
        for mode in MODES {
            let (d, e) = crate::tx::tests::db();
            let dir = files_dir(&d, "x");
            let mut req = write_input(&dir, format, text.as_bytes(), mode);
            req.on_invalid = OnInvalid::Skip;
            let s = import(&e, &req).unwrap();
            let kept = want.iter().flatten().count() as u64;
            let mut got = vec![None; want.len()];
            for (uid, _, props) in content(&e, DEFAULT_GRAPH_ID).nodes {
                let v = &props.iter().find(|(k, _)| k == "v").unwrap().1;
                got[uid as usize] = Some(annotated(v, &NoContents));
            }
            for ((v, got), want) in values.iter().zip(&got).zip(want) {
                assert_eq!(got.as_deref(), *want, "{format:?} {mode:?}: {v:?}");
            }
            assert_eq!(
                (s.nodes, s.invalid),
                (kept, want.len() as u64 - kept),
                "{format:?}"
            );
        }
    }
}

/// rmp #436: a typed temporal text of an import is the value a literal of
/// the same text gives, or an invalid record.
#[test]
fn an_imported_temporal_text_is_the_value_it_states() {
    use crate::types::tests::{STATED, stated_types};
    let (mut values, mut want) = (Vec::new(), Vec::new());
    for (literal, text, stated) in STATED {
        // An empty CSV field is no value at all.
        for t in stated_types(literal) {
            values.push(((*t).to_owned(), (*text).to_owned()));
            want.push(stated.filter(|w| w.starts_with(&format!("{t}:"))));
        }
    }
    typed_texts_import_as(&values, &want);
}

/// rmp #439: an impossible point is an invalid record in each text format;
/// a longitude outside its range is wrapped. (A record with a repeated field
/// needs no such test: no property holds a record.)
#[test]
fn an_impossible_point_is_an_invalid_record() {
    let cases = [
        ("POINT", "{srid: 7203, x: NaN, y: 0.0}", None),
        ("POINT", "{srid: 9157, x: 0.0, y: 0.0, z: Infinity}", None),
        ("POINT", "{srid: 4326, x: 0.0, y: 90.5}", None),
        ("POINT", "{srid: 4979, x: 0.0, y: -91.0, z: 0.0}", None),
        (
            "LIST<POINT>",
            "[POINT '{srid: 4326, x: 0.0, y: 91.0}']",
            None,
        ),
        (
            "POINT",
            "{srid: 4326, x: 180.0, y: 90.0}",
            Some("POINT:{srid: 4326, x: 180.0, y: 90.0}"),
        ),
        (
            "POINT",
            "{srid: 4326, x: 181.0, y: -90.0}",
            Some("POINT:{srid: 4326, x: -179.0, y: -90.0}"),
        ),
    ];
    let values: Vec<_> = cases
        .iter()
        .map(|c| (c.0.to_owned(), c.1.to_owned()))
        .collect();
    typed_texts_import_as(&values, &cases.map(|c| c.2));
}

/// rmp #439: a Neo4j point map that states no possible point, or states
/// one twice or in part, is an invalid record.
#[test]
fn a_neo4j_point_map_is_read_whole_or_refused() {
    for mode in MODES {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        for (map, want) in [
            ("{x:1.0,y:2.0}", Some("{srid: 7203, x: 1.0, y: 2.0}")),
            (
                "{longitude:-190,latitude:90}",
                Some("{srid: 4326, x: 170.0, y: 90.0}"),
            ),
            (
                "{x:1,y:2,z:3,crs:'wgs-84-3d'}",
                Some("{srid: 4979, x: 1.0, y: 2.0, z: 3.0}"),
            ),
            ("{x:NaN,y:0}", None),
            ("{x:inf,y:0}", None),
            ("{x:1e999,y:0}", None),
            ("{latitude:91,longitude:0}", None),
            ("{x:0,y:-90.5,crs:wgs-84}", None),
            ("{x:1,y:2,x:3}", None),
            ("{x:1,y:2,X:3}", None),
            ("{x:1,y:2,longitude:3}", None),
            ("{x:1,longitude:3,latitude:4}", None),
            ("{x:1,y:2,z:3,height:4}", None),
            ("{x:1,y:2,w:3}", None),
            ("{x:1,y:2,z}", None),
            ("{x:1,y:2,z:}", None),
            ("{x:1,y:2,}", None),
        ] {
            let text = format!(":ID,p:point\n1,\"{map}\"\n");
            let r = import(&e, &write_input(&dir, Format::Csv, text.as_bytes(), mode));
            match want {
                None => assert_eq!(r.expect_err(map).code(), "22018", "{map}"),
                Some(want) => {
                    r.unwrap_or_else(|err| panic!("{map}: {err}"));
                    let q = crate::query::exec::tests::support::rows;
                    let r = q(&e, "MATCH (n) RETURN n.p AS p");
                    assert_eq!(crate::types::lexical::lexical(&r[0][0]), want, "{map}");
                    q(&e, "MATCH (n) DELETE n");
                }
            }
            assert_eq!(size(&e), (0, 0), "{map}");
        }
    }
}

/// rmp #445: a label, an edge type or a property name that is empty or
/// holds U+0000 makes its record invalid in each format that can write it.
#[test]
fn an_empty_or_nul_name_is_an_invalid_record() {
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    let node = |labels: &str, props: &str| {
        format!(
            "{{\"type\":\"node\",\"id\":\"1\",\"labels\":[{labels}],\"properties\":{{{props}}}}}\n"
        )
    };
    for name in ["\"\"", "\"a\\u0000b\""] {
        let edge = format!(
            "{}{{\"type\":\"relationship\",\"id\":\"2\",\"label\":{name},\
             \"start\":{{\"id\":\"1\"}},\"end\":{{\"id\":\"1\"}}}}\n",
            node("", "")
        );
        for text in [node(name, ""), node("", &format!("{name}:1")), edge] {
            refused(&e, &dir, Format::JsonLines, text.as_bytes(), "22N11", &text);
        }
    }
    for text in [
        ":ID,:LABEL\n1,A;\n",
        ":ID,:LABEL\n1,a\0b\n",
        ":ID,a\0b\n1,x\n",
    ] {
        refused(&e, &dir, Format::Csv, text.as_bytes(), "22N11", text);
    }
    let xml = "<graphml xmlns=\"http://graphml.graphdrawing.org/xmlns\">\
        <key id=\"k\" attr.name=\"\"/><graph><node id=\"1\">\
        <data key=\"k\">x</data></node></graph></graphml>";
    refused(
        &e,
        &dir,
        Format::GraphMl,
        xml.as_bytes(),
        "22N11",
        "GraphML",
    );
    assert_intact(&e, "after the refused imports");
}

/// rmp #439, #445: a database written before the names and the points were
/// checked is exported with what it holds; an import into a new database
/// refuses the export.
#[test]
fn old_names_and_points_are_exported() {
    use crate::catalog::TokenKind;
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    let old = crate::types::Point::stored(crate::types::Srid::Wgs84_2D, &[500.0, 91.0]).unwrap();
    let old = Value::Point(Box::new(old));
    let label = e.create_token(TokenKind::Label, "").unwrap();
    let key = e.create_token(TokenKind::PropertyKey, "a\0b").unwrap();
    let uid = e.token(TokenKind::PropertyKey, "uid").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let mut props = vec![(key, old.clone()), (uid, Value::Int(0))];
    props.sort_by_key(|p| p.0);
    tx.create_node(&g, &[label], &props).unwrap();
    tx.commit().unwrap();
    let held = content(&e, DEFAULT_GRAPH_ID).nodes;
    assert_eq!(held[0].1, [""]);
    assert_eq!(held[0].2[0], ("a\0b".to_owned(), old));
    for format in [Format::Csv, Format::JsonLines, Format::Dump] {
        let names = export_graph(&e, DEFAULT_GRAPH_ID, format, &dir, &format!("{format:?}"));
        let bytes = std::fs::read(dir.join(&names[0])).unwrap();
        let point = b"{srid: 4326, x: 500.0, y: 91.0}";
        let written = format == Format::Dump || bytes.windows(point.len()).any(|w| w == point);
        assert!(written, "{format:?}");
        let (_d, new) = crate::tx::tests::db();
        let g = new_graph(&new, "back");
        let req = request(
            format,
            "/public/back",
            &dir,
            &names,
            &format!("{format:?}-r"),
        );
        assert!(import(&new, &req).is_err(), "{format:?}");
        assert!(content(&new, g).nodes.is_empty(), "{format:?}");
    }
}

/// Asserts that an import of `text` in both modes fails with `code`, names
/// the record `record` in its report, and stores nothing.
fn refused_at(format: Format, text: &str, code: &str, record: u64) {
    for mode in MODES {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        let err = import(&e, &write_input(&dir, format, text.as_bytes(), mode)).expect_err(text);
        assert_eq!(err.code(), code, "{text} {mode:?}: {err}");
        assert_eq!(size(&e), (0, 0), "{text} {mode:?}");
        let report = report_lines(&dir, "r");
        assert_eq!(report.len(), 1, "{text} {mode:?}");
        assert_eq!(report[0]["file"], "in", "{text} {mode:?}");
        assert_eq!(report[0]["record"], record, "{text} {mode:?}");
        assert_eq!(report[0]["gqlstatus"], code, "{text} {mode:?}");
    }
}

/// rmp #452: a JSON object with one key twice is an invalid line, whatever
/// the object, the spelling of the key and the two values. Colons and
/// braces inside strings are text.
#[test]
fn a_repeated_json_key_is_an_invalid_line() {
    const A: &str = r#"{"type":"node","id":"1","labels":["L"],"properties":{"a":1,"b":[1,2]}}"#;
    for bad in [
        r#"{"type":"node","id":"2","properties":{"a":1,"a":2}}"#,
        r#"{"type":"node","id":"2","properties":{"a":1,"a":1}}"#,
        r#"{"type":"node","id":"2","properties":{"a":1,"b":3,"\u0061":2}}"#,
        r#"{"type":"node","id":"2","properties":{"":1,"":2}}"#,
        r#"{"type":"node","id":"2","id":"3"}"#,
        r#"{"type":"node","type":"node","id":"2"}"#,
        r#"{"type":"node","id":"2","labels":["A"],"labels":["B"]}"#,
        r#"{"type":"node","id":"2","properties":{"a":1},"properties":{"b":2}}"#,
        r#"{"type":"node","id":"2","properties":{"a":1},"properties":{}}"#,
        r#"{"type":"node","id":"2","properties":{"a":{"$lpg_type":"DATE","$value":"2020-01-01","$value":"2021-01-01"}}}"#,
        r#"{"type":"node","id":"2","properties":{"a":[{"$lpg_type":"DATE","$lpg_type":"DATE","$value":"2020-01-01"}]}}"#,
        r#"{"type":"relationship","id":"2","label":"R","label":"S","start":{"id":"1"},"end":{"id":"1"}}"#,
        r#"{"type":"relationship","id":"2","label":"R","start":{"id":"9","id":"1"},"end":{"id":"1"}}"#,
        r#"{"type":"relationship","id":"2","label":"R","start":{"id":"1"},"end":{"id":"1"},"properties":{"w":1,"w":2}}"#,
        r#"{"type":"node","id":"2","unknown":{"a":1,"a":2}}"#,
    ] {
        refused_at(Format::JsonLines, &format!("{A}\n{bad}\n"), "22N05", 2);
        // A long line, whose memory is charged.
        let long = bad.replacen("{", &format!("{{\"pad\":\"{}\",", "x{:,".repeat(60_000)), 1);
        refused_at(Format::JsonLines, &format!("{A}\n{long}\n"), "22N05", 2);
    }
    let good = [
        A,
        r#"{"type":"node","id":"2","properties":{"a":"{\"a\":1,\"a\":2}","A":":"}}"#,
        r#" { "type" : "node" , "id" : "3" , "properties" : { "a" : [ ":" , "\\" ] , "b:" : "\\\":" } } "#,
        r#"{"type":"relationship","id":"4","label":"R","start":{"id":"1"},"end":{"id":"3"},"properties":{"id":1,"a":2}}"#,
    ];
    let good = good.join("\n");
    for mode in MODES {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        import(
            &e,
            &write_input(&dir, Format::JsonLines, good.as_bytes(), mode),
        )
        .unwrap();
        assert_eq!(size(&e), (3, 1), "{mode:?}");
        let c = rows(
            &e,
            "MATCH (n) WHERE n.a = '{\"a\":1,\"a\":2}' RETURN n.A AS x",
        );
        assert_eq!(c, [[Value::string(":")]], "{mode:?}");
    }
}

/// rmp #453: the forms of a `double` and a `float` column, alone and in an
/// array, are those that Neo4j 2026.09.0 imports, but for a number past the
/// range of the type and a hexadecimal one.
#[test]
fn a_csv_float_is_the_number_it_states() {
    let inf = f64::INFINITY;
    let good = [
        ("NaN", f64::NAN),
        ("+NaN", f64::NAN),
        ("-NaN", f64::NAN),
        ("Infinity", inf),
        ("+Infinity", inf),
        ("-Infinity", -inf),
        ("1", 1.0),
        ("1.5", 1.5),
        ("+1.5", 1.5),
        ("-1.5", -1.5),
        ("5.", 5.0),
        (".5", 0.5),
        ("1E5", 1e5),
        ("1e40", 1e40),
        ("0.1", 0.1),
        ("-0.0", -0.0),
        ("1.7976931348623157e308", f64::MAX),
        ("5e-324", 5e-324),
        ("1.5f", 1.5),
        ("1.5F", 1.5),
        ("1d", 1.0),
        ("1D", 1.0),
        (" 1.5 ", 1.5),
    ];
    let bad = [
        "1e999",
        "-1e999",
        "1.8e308",
        "1e999d",
        "inf",
        "-inf",
        "INF",
        "infinity",
        "INFINITY",
        "infinit",
        "nan",
        "-nan",
        "NAN",
        "nanf",
        "nand",
        "infd",
        "Infinityd",
        "1_0",
        "1,5",
        "x",
        ".",
        "e5",
        "1e",
        "f",
        "+",
        " ",
        "1.5dd",
        "0x1p3",
    ];
    for t in ["double", "float", "DOUBLE"] {
        let mut nodes = format!(":ID,uid:int,v:{t},a:{t}[]\n");
        for (i, (text, _)) in good.iter().enumerate() {
            nodes += &format!("{i},{i},{text},{text};2;{text}\n");
        }
        nodes += &format!("{0},{0},,\n", good.len());
        for mode in MODES {
            let (d, e) = crate::tx::tests::db();
            let dir = files_dir(&d, "x");
            import(&e, &write_input(&dir, Format::Csv, nodes.as_bytes(), mode)).unwrap();
            let held = content(&e, DEFAULT_GRAPH_ID).nodes;
            assert_eq!(held.len(), good.len() + 1);
            for (uid, _, props) in held {
                let get = |k: &str| props.iter().find(|p| p.0 == k).map(|p| &p.1);
                // An empty field is no value.
                let Some((text, want)) = good.get(uid as usize) else {
                    assert_eq!((get("v"), get("a")), (None, None));
                    continue;
                };
                let want = Value::Float(*want);
                let list = Value::List(vec![want.clone(), Value::Float(2.0), want.clone()].into());
                assert!(bit_eq(get("v").unwrap(), &want), "{t} {text:?}: {props:?}");
                assert!(bit_eq(get("a").unwrap(), &list), "{t} {text:?}: {props:?}");
            }
        }
        for text in bad {
            for (ty, v) in [
                (t.to_owned(), text.to_owned()),
                (format!("{t}[]"), format!("1;{text}")),
            ] {
                let file = format!(":ID,v:{ty}\n1,1\n2,\"{v}\"\n");
                refused_at(Format::Csv, &file, "22018", 3);
            }
        }
    }
}

/// rmp #453: in GraphML and JSON Lines too, a number past the range of a
/// float is no infinity; the words that GraphML writers use for one are.
#[test]
fn a_float_past_its_range_is_an_invalid_record() {
    let xml = |ty: &str, v: &str| {
        format!(
            "<graphml xmlns=\"http://graphml.graphdrawing.org/xmlns\">\
             <key id=\"v\" for=\"node\" attr.name=\"v\" attr.type=\"{ty}\"/><graph>\
             <node id=\"1\"><data key=\"v\">1</data></node>\
             <node id=\"2\"><data key=\"v\">{v}</data></node></graph></graphml>"
        )
    };
    for v in ["1e999", "-1e999", "1.8e308"] {
        for ty in ["double", "float"] {
            refused_at(Format::GraphMl, &xml(ty, v), "22018", 2);
        }
        let node = |i: u8, v: &str| {
            format!("{{\"type\":\"node\",\"id\":\"{i}\",\"properties\":{{\"v\":{v}}}}}\n")
        };
        let text = node(1, "1.0") + &node(2, v);
        refused_at(Format::JsonLines, &text, "22N05", 2);
    }
    for (v, want) in [
        ("INF", f64::INFINITY),
        ("inf", f64::INFINITY),
        ("-INF", f64::NEG_INFINITY),
        ("-Infinity", f64::NEG_INFINITY),
        ("NaN", f64::NAN),
        ("nan", f64::NAN),
        ("1e40", 1e40),
    ] {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        import(
            &e,
            &write_input(&dir, Format::GraphMl, xml("double", v).as_bytes(), MODES[0]),
        )
        .unwrap();
        let r = rows(&e, "MATCH (n) RETURN n.v AS v");
        assert!(
            r.iter().any(|r| bit_eq(&r[0], &Value::Float(want))),
            "{v}: {r:?}"
        );
    }
}

/// rmp #453: NaN, both infinities and the extreme finite numbers come back
/// from each format that lpg writes, alone, in a list and in a mixed
/// property.
#[test]
fn every_float_survives_an_export() {
    let floats = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        5e-324,
        -0.0,
        0.0,
        1e40,
        0.1,
    ];
    let mut nodes: Vec<GenNode> = Vec::new();
    for (i, x) in floats.into_iter().enumerate() {
        let x = Value::Float(x);
        nodes.push(GenNode {
            labels: vec![],
            props: vec![
                ("uid".into(), Value::Int(i as i64)),
                ("v".into(), x.clone()),
                ("l".into(), Value::List(vec![x.clone(), x.clone()].into())),
                ("m".into(), if i % 2 == 0 { x } else { Value::Int(1) }),
            ],
        });
    }
    let (d, e) = crate::tx::tests::db();
    load_generated(&e, DEFAULT_GRAPH_ID, &nodes, &[]);
    let want = content(&e, DEFAULT_GRAPH_ID);
    let dir = files_dir(&d, "x");
    for format in [
        Format::Csv,
        Format::JsonLines,
        Format::GraphMl,
        Format::Dump,
    ] {
        let names = export_graph(&e, DEFAULT_GRAPH_ID, format, &dir, &format!("{format:?}"));
        for mode in MODES {
            let (_d, new) = crate::tx::tests::db();
            let g = new_graph(&new, "back");
            let r = format!("{format:?}-{mode:?}");
            let mut req = request(format, "/public/back", &dir, &names, &r);
            req.mode = mode;
            import(&new, &req).unwrap();
            assert_same_in(&want, &content(&new, g), &r, false);
        }
    }
}

/// Imports `text` in both modes, whole, and hands each database to `f`.
fn imports(format: Format, text: &str, f: impl Fn(&Engine, &str)) {
    for mode in MODES {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        let s = import(&e, &write_input(&dir, format, text.as_bytes(), mode))
            .unwrap_or_else(|err| panic!("{text} {mode:?}: {err}"));
        assert_eq!(s.invalid, 0, "{text} {mode:?}");
        f(&e, &format!("{text} {mode:?}"));
    }
}

fn strings(items: &[&str]) -> Value {
    Value::List(
        items
            .iter()
            .map(|s| Value::string(s))
            .collect::<Vec<_>>()
            .into(),
    )
}

/// rmp #470: the text of a CSV column gives the value that Neo4j's import
/// gives, which `tools/expected-values/import_texts.py` wrote in the table,
/// or the value that the table states for lpg with its reason.
#[test]
fn import_texts_give_the_values_of_neo4j() {
    let mut wrong = Vec::new();
    for line in include_str!("import-texts.tsv").lines() {
        let row: Vec<&str> = line.split('\t').collect();
        if line.starts_with('#') {
            continue;
        }
        let text: String = serde_json::from_str(row[1]).unwrap();
        let want = row.get(3).map_or(row[2], |ours| {
            ours.split_once(" -- ").expect("a value and a reason").0
        });
        // lpg has no column type `duration` of its own name.
        let ty = row[0].replace("duration", "lpg:DURATION");
        let input = format!(
            ":ID,uid:int,v:{}\n1,1,\"{}\"\n",
            ty,
            text.replace('"', "\"\"")
        );
        for mode in MODES {
            let (d, e) = crate::tx::tests::db();
            let dir = files_dir(&d, "x");
            let got = match import(&e, &write_input(&dir, Format::Csv, input.as_bytes(), mode)) {
                Err(err) if ["22018", "22007", "22G0H"].contains(&err.code()) => {
                    "refused".to_owned()
                }
                Err(err) => err.to_string(),
                Ok(_) => {
                    let nodes = content(&e, DEFAULT_GRAPH_ID).nodes;
                    let v = nodes[0].2.iter().find(|(k, _)| k == "v");
                    v.map_or("-".to_owned(), |(_, v)| crate::types::lexical::lexical(v))
                }
            };
            if got != want {
                wrong.push(format!("{}\t{}\t{got}\tnot {want}", row[0], row[1]));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// rmp #456: a `string[]` and a `:LABEL` field split at the delimiter and
/// nowhere else, and keep every other character. The lists are those that
/// `neo4j-admin database import` 2026.09.0 gave for these texts.
#[test]
fn a_backslash_in_a_csv_list_or_label_is_text() {
    let cases: &[(&str, &[&str])] = &[
        (r"C:\dir;D:\new", &[r"C:\dir", r"D:\new"]),
        ("a;b", &["a", "b"]),
        (r"a\;b", &[r"a\", "b"]),
        (r"a\\b;c", &[r"a\\b", "c"]),
        (r"c;d\", &["c", r"d\"]),
        (r"c\", &[r"c\"]),
        (r"\", &[r"\"]),
        (r"\\;x", &[r"\\", "x"]),
        (" a ; b ", &[" a ", " b "]),
        (r#""a;b";c"#, &[r#""a"#, r#"b""#, "c"]),
        (r#"a"b;c"#, &[r#"a"b"#, "c"]),
        (r"\n;\t", &[r"\n", r"\t"]),
        (r#"\"q\";z"#, &[r#"\"q\""#, "z"]),
    ];
    // An empty item is a string of a list; a label cannot be empty.
    let empty: &[(&str, &[&str])] = &[
        ("a;;b", &["a", "", "b"]),
        (";a", &["", "a"]),
        ("a;", &["a", ""]),
    ];
    let quoted = |t: &str| format!("\"{}\"", t.replace('"', "\"\""));
    let mut lists = ":ID,uid:int,v:string[]\n".to_owned();
    let mut labels = ":ID,uid:int,:LABEL\n".to_owned();
    for (i, (t, _)) in cases.iter().chain(empty).enumerate() {
        lists += &format!("{i},{i},{}\n", quoted(t));
        if i < cases.len() {
            labels += &format!("{i},{i},{}\n", quoted(t));
        }
    }
    imports(Format::Csv, &lists, |e, what| {
        let got = content(e, DEFAULT_GRAPH_ID).nodes;
        assert_eq!(got.len(), cases.len() + empty.len(), "{what}");
        for (n, (t, want)) in got.iter().zip(cases.iter().chain(empty)) {
            assert_eq!(n.2[1], ("v".to_owned(), strings(want)), "{t}: {what}");
        }
    });
    imports(Format::Csv, &labels, |e, what| {
        let got = content(e, DEFAULT_GRAPH_ID).nodes;
        assert_eq!(got.len(), cases.len(), "{what}");
        for (n, (t, want)) in got.iter().zip(cases) {
            let mut want = want.to_vec();
            want.sort_unstable();
            assert_eq!(n.1, want, "{t}: {what}");
        }
    });
}

/// rmp #456: GraphML labels split at `:` and an edge type is its whole
/// text, as APOC writes them.
#[test]
fn a_backslash_or_colon_in_a_graphml_name_is_text() {
    let xml = r#"<graphml xmlns="http://graphml.graphdrawing.org/xmlns">
        <key id="labels" for="node" attr.name="labels"/>
        <key id="label" for="edge" attr.name="label"/>
        <key id="uid" for="node" attr.name="uid" attr.type="long"/>
        <key id="eid" for="edge" attr.name="eid" attr.type="long"/>
        <graph edgedefault="directed"><node id="1"><data key="labels">:C\dir:a\\b:\:end\</data>
        <data key="uid">1</data></node>
        <edge source="1" target="1"><data key="label">a:b\c\</data><data key="eid">1</data></edge>
        </graph></graphml>"#;
    imports(Format::GraphMl, xml, |e, what| {
        let c = content(e, DEFAULT_GRAPH_ID);
        assert_eq!(c.nodes[0].1, [r"C\dir", r"\", r"a\\b", r"end\"], "{what}");
        assert_eq!(c.edges[0].3, r"a:b\c\", "{what}");
    });
}

lpg_test! {
    /// rmp #456: labels, edge types, strings and string lists made of the
    /// characters that the text formats use come back from an export.
    fn names_and_lists_of_separators_survive_an_export(ctx) {
        const PARTS: [&str; 12] =
            ["\\", "\\", ";", ";", ":", ":", "\"", ",", "'", "a", " ", "]"];
        // The first graph always has a list and a label of every kind.
        for round in 0..12 {
            let mut word = |pool: &[&str]| -> String {
                (0..ctx.rng().random_range(1..5)).map(|_| pick(ctx.rng(), pool)).collect()
            };
            let mut nodes: Vec<GenNode> = (0..6)
                .map(|i| GenNode {
                    labels: vec![word(&PARTS), format!("L{}", word(&PARTS))],
                    props: vec![
                        ("uid".into(), Value::Int(i)),
                        ("s".into(), Value::string(&word(&PARTS))),
                        ("l".into(), strings(&[&word(&PARTS), &word(&PARTS)])),
                        // Never the delimiter: the column stays `string[]`.
                        ("p".into(), strings(&[&word(&["\\", ":", "\"", "a"]), "\\"])),
                    ],
                })
                .collect();
            if round == 0 {
                nodes[0].labels = vec!["a;b\\".into(), "\\;".into(), ":".into()];
                nodes[0].props[2].1 = strings(&["a;b\\", "\\;", "\\\\"]);
            }
            let edges: Vec<GenEdge> = (0..6)
                .map(|i| GenEdge {
directed: true,
                    src: i,
                    dst: 0,
                    ty: word(&PARTS),
                    props: vec![
                        ("eid".into(), Value::Int(i as i64)),
                        ("l".into(), strings(&[&word(&PARTS)])),
                    ],
                })
                .collect();
            let (d, e) = crate::tx::tests::db();
            load_generated(&e, DEFAULT_GRAPH_ID, &nodes, &edges);
            let want = content(&e, DEFAULT_GRAPH_ID);
            let dir = files_dir(&d, "x");
            for format in TEXT_FORMATS {
                let stem = format!("{format:?}");
                let names = export_graph(&e, DEFAULT_GRAPH_ID, format, &dir, &stem);
                for (i, mode) in MODES.into_iter().enumerate() {
                    let g = new_graph(&e, &format!("{stem}{i}"));
                    let r = format!("{stem}-{i}");
                    let path = format!("/public/{stem}{i}");
                    let mut req = request(format, &path, &dir, &names, &r);
                    req.mode = mode;
                    import(&e, &req).unwrap_or_else(|err| panic!("{r}: {err}"));
                    assert_same(&want, &content(&e, g), &r);
                }
            }
        }
    }
}

/// rmp #457: a key that the format does not have makes its line invalid, at
/// each level of both kinds of line; what APOC writes is read.
#[test]
fn an_unknown_json_key_is_an_invalid_line() {
    const A: &str = r#"{"type":"node","id":"1","labels":["L"],"properties":{"uid":1}}"#;
    for bad in [
        r#"{"type":"node","id":"2","propertes":{"a":1}}"#,
        r#"{"type":"node","id":"2","label":"A"}"#,
        r#"{"type":"node","id":"2","label":["A"],"properties":{"a":1}}"#,
        r#"{"type":"node","id":"2","start":{"id":"1"}}"#,
        r#"{"type":"node","id":"2","":null}"#,
        r#"{"type":"relationship","id":"2","label":"R","labels":["R"],"start":{"id":"1"},"end":{"id":"1"}}"#,
        r#"{"type":"relationship","id":"2","label":"R","start":{"id":"1"},"end":{"id":"1"},"props":{"w":1}}"#,
        r#"{"type":"relationship","id":"2","label":"R","start":{"id":"1","weight":1},"end":{"id":"1"}}"#,
        r#"{"type":"relationship","id":"2","label":"R","start":{"id":"1"},"end":{"id":"1","label":"L"}}"#,
        r#"{"type":"node","id":"2","properties":{"a":{"$lpg_type":"DATE","$value":"2020-01-01","zone":"Z"}}}"#,
    ] {
        refused_at(Format::JsonLines, &format!("{A}\n{bad}\n"), "22N05", 2);
    }
    // `apoc.export.json` with its defaults: the ends repeat their nodes.
    let good = [
        A,
        r#"{"id":"2","type":"relationship","label":"R","properties":{"eid":1,"propertes":2,"label":3},"start":{"id":"1","labels":["L"],"properties":{"uid":1}},"end":{"id":"1","labels":["L"],"properties":{"uid":1}}}"#,
    ];
    imports(Format::JsonLines, &good.join("\n"), |e, what| {
        let edges = content(e, DEFAULT_GRAPH_ID).edges;
        let names: Vec<&str> = edges[0].4.iter().map(|p| &*p.0).collect();
        assert_eq!(names, ["eid", "label", "propertes"], "{what}");
    });
}

/// rmp #457: an integer outside the range of its type is never a rounded
/// float, alone, in a list or as an identifier; other numbers are read.
#[test]
fn a_json_integer_past_its_range_is_an_invalid_line() {
    let node = |i: u8, v: &str| {
        format!("{{\"type\":\"node\",\"id\":\"{i}\",\"properties\":{{\"uid\":{i},\"v\":{v}}}}}\n")
    };
    let long = format!("1{}", "0".repeat(300));
    for v in [
        "18446744073709551616",
        "9223372036854775808",
        "18446744073709551615",
        "-9223372036854775809",
        "-18446744073709551616",
        "[1,18446744073709551616]",
        "[1.5e300,\"1\\\"\",-9223372036854775809]",
        &long,
    ] {
        refused_at(Format::JsonLines, &(node(1, "1") + &node(2, v)), "22003", 2);
    }
    // Two identifiers that round to one float.
    let text = r#"{"type":"node","id":"18446744073709552000"}
{"type":"node","id":18446744073709551617}"#;
    refused_at(Format::JsonLines, text, "22003", 2);
    let cases = [
        ("9223372036854775807", Value::Int(i64::MAX)),
        ("-9223372036854775808", Value::Int(i64::MIN)),
        (
            "9223372036854775808.0",
            Value::Float(9_223_372_036_854_775_808.0),
        ),
        (
            "18446744073709551616e0",
            Value::Float(18_446_744_073_709_551_616.0),
        ),
        ("1E30", Value::Float(1e30)),
        ("-1e+300", Value::Float(-1e300)),
        ("-0", Value::Float(-0.0)),
        (
            "\"a\\\\\\\" 18446744073709551616\"",
            Value::string("a\\\" 18446744073709551616"),
        ),
        (
            "[1e300,\"18446744073709551616\"]",
            Value::List(vec![Value::Float(1e300), Value::string("18446744073709551616")].into()),
        ),
    ];
    for (v, want) in cases {
        imports(Format::JsonLines, &node(1, v), |e, what| {
            let got = &content(e, DEFAULT_GRAPH_ID).nodes[0].2[1].1;
            assert!(bit_eq(got, &want), "{what}: {got:?}");
        });
    }
}

/// A GraphML document with the graph attributes `graph`, a node `1`, then
/// `body`.
fn graphml(graph: &str, body: &str) -> String {
    format!(
        "<graphml xmlns=\"http://graphml.graphdrawing.org/xmlns\">\
         <key id=\"labels\" for=\"node\" attr.name=\"labels\"/>\
         <key id=\"label\" for=\"edge\" attr.name=\"label\"/>\
         <key id=\"a\" for=\"node\" attr.name=\"a\"/>\
         <key id=\"b\" for=\"node\" attr.name=\"a\"/>\
         <key id=\"w\" for=\"edge\" attr.name=\"w\" attr.type=\"int\"/>\
         <key id=\"x\" for=\"edge\" attr.name=\"w\" attr.type=\"int\"/>\
         <graph{graph}><node id=\"1\"/>{body}</graph></graphml>"
    )
}

/// rmp #580: a GraphML edge is directed or not by its own attribute, else by
/// its graph's; another text than a boolean is an invalid record.
#[test]
fn a_graphml_edge_takes_its_direction_from_itself_or_its_graph() {
    const UNDIRECTED: &str = " edgedefault=\"undirected\"";
    const DIRECTED: &str = " edgedefault=\"directed\"";
    let edge = |a: &str| {
        graphml(
            "",
            &format!("<edge source=\"1\" target=\"1\"{a}><data key=\"label\">R</data></edge>"),
        )
    };
    let with = |g: &str, a: &str| edge(a).replacen("<graph>", &format!("<graph{g}>"), 1);
    // The record is the element's ordinal: the node is the first.
    refused_at(
        Format::GraphMl,
        &with(DIRECTED, " directed=\"no\""),
        "22N05",
        2,
    );
    for (g, a, directed) in [
        (DIRECTED, "", true),
        (DIRECTED, " directed=\"true\"", true),
        (UNDIRECTED, " directed=\"true\"", true),
        ("", "", true),
        (DIRECTED, " directed=\"false\"", false),
        (UNDIRECTED, "", false),
        (UNDIRECTED, " directed=\"false\"", false),
        (UNDIRECTED, " directed=\"0\"", false),
        ("", " directed=\"false\"", false),
    ] {
        imports(Format::GraphMl, &with(g, a), |e, what| {
            assert_eq!(size(e), (1, 1), "{what}");
            for (pattern, held) in [("-[e]->", directed), ("~[e]~", !directed)] {
                let gql = format!("MATCH (){pattern}() RETURN COUNT(*) AS c");
                let got = crate::query::exec::tests::support::rows(e, &gql);
                assert_eq!(got, [[Value::Int(i64::from(held))]], "{what} {pattern}");
            }
        });
    }
}

/// rmp #458: two data of one key, or of two keys with one name, make a node
/// or an edge an invalid record.
#[test]
fn repeated_graphml_data_is_an_invalid_record() {
    let node = |data: &str| format!("<node id=\"2\">{data}</node>");
    let edge = |data: &str| format!("<edge source=\"1\" target=\"1\">{data}</edge>");
    const R: &str = "<data key=\"label\">R</data>";
    for body in [
        node("<data key=\"a\">1</data><data key=\"a\">2</data>"),
        node("<data key=\"a\">1</data><data key=\"a\">1</data>"),
        node("<data key=\"a\">1</data><data key=\"b\">2</data>"),
        node("<data key=\"labels\">:A</data><data key=\"labels\">:B</data>"),
        edge(&format!(
            "{R}<data key=\"w\">1</data><data key=\"w\">2</data>"
        )),
        edge(&format!(
            "{R}<data key=\"x\">1</data><data key=\"w\">2</data>"
        )),
        edge(&format!("{R}{R}")),
    ] {
        refused_at(Format::GraphMl, &graphml("", &body), "22N05", 2);
    }
}

/// rmp #458: what lpg cannot hold fails the import instead of being dropped
/// or read as the data of another element, and so does a document that
/// ends early.
#[test]
fn graphml_that_lpg_cannot_hold_is_refused() {
    let whole = graphml("", "<node id=\"2\"/><node id=\"3\"/>");
    let cut = whole.split("<node id=\"3\"").next().unwrap().to_owned();
    for text in [
        graphml(
            "",
            "<node id=\"2\"><graph edgedefault=\"directed\"><node id=\"3\">\
             <data key=\"a\">1</data></node></graph></node>",
        ),
        graphml("", "<hyperedge><endpoint node=\"1\"/></hyperedge>"),
        graphml(
            "",
            "<node id=\"2\"><port name=\"p\"><data key=\"a\">1</data></port></node>",
        ),
        graphml("", "<node id=\"2\"><data key=\"a\">x<b>y</b></data></node>"),
        graphml(" edgedefault=\"both\"", ""),
        whole.replacen("id=\"b\"", "id=\"a\"", 1),
        cut,
    ] {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        refused(&e, &dir, Format::GraphMl, text.as_bytes(), "22N05", &text);
    }
    imports(Format::GraphMl, &whole, |e, what| {
        assert_eq!(size(e), (3, 0), "{what}");
    });
    // A description, an extension and the graph's own data are no elements.
    let other = graphml(
        "",
        "<desc>d</desc><data key=\"a\">1</data><node id=\"2\"><desc>d</desc>\
         <y:node xmlns:y=\"urn:y\"/><data key=\"a\">1</data></node>",
    );
    imports(Format::GraphMl, &other, |e, what| {
        assert_eq!(size(e), (2, 0), "{what}");
        assert_eq!(
            rows(e, "MATCH (n) WHERE n.a = '1' RETURN n.a AS a").len(),
            1,
            "{what}"
        );
    });
}

/// rmp #458: a key belongs to the elements its `for` names: APOC writes one
/// identifier for a node and an edge property of one name, which may differ
/// in type, and a default is not for the other elements.
#[test]
fn a_graphml_key_is_for_the_elements_it_names() {
    let text = r#"<graphml xmlns="http://graphml.graphdrawing.org/xmlns">
        <key id="k" for="node" attr.name="k" attr.type="string"/>
        <key id="k" for="edge" attr.name="k" attr.type="long"/>
        <key id="n" for="node" attr.name="n" attr.type="long"><default>1</default></key>
        <key id="e" for="edge" attr.name="e" attr.type="long"><default>2</default></key>
        <key id="all" for="all" attr.name="all" attr.type="long"><default>3</default></key>
        <key id="label" for="edge" attr.name="label" attr.type="string"/>
        <graph edgedefault="directed"><node id="1"><data key="k">07</data></node>
        <edge source="1" target="1"><data key="label">R</data><data key="k">07</data></edge>
        </graph></graphml>"#;
    imports(Format::GraphMl, text, |e, what| {
        let q = "MATCH (a)-[r]->() RETURN a.k AS a, a.n AS b, a.e AS c, a.\"all\" AS d, \
                 r.k AS e, r.n AS f, r.e AS g, r.\"all\" AS h";
        let int = Value::Int;
        assert_eq!(
            rows(e, q),
            [[
                Value::string("07"),
                int(1),
                Value::Null,
                int(3),
                int(7),
                Value::Null,
                int(2),
                int(3)
            ]],
            "{what}"
        );
    });
}

// ---------------------------------------------------------------------------
// rmp #459: files that lose data. The CSV cases were measured with
// `neo4j-admin database import` 2026.09.0, multi-line fields aside.

/// Asserts that an import of `text`, with either option for invalid
/// records, fails with 22N05 and a reason that holds each of `names`, and
/// stores nothing. Returns the report's lines with skip.
fn file_refused(format: Format, text: &[u8], names: &[&str]) -> Vec<serde_json::Value> {
    let what = String::from_utf8_lossy(text);
    let mut report = Vec::new();
    for mode in MODES {
        for option in [OnInvalid::Abort, OnInvalid::Skip] {
            let (d, e) = crate::tx::tests::db();
            let dir = files_dir(&d, "x");
            let mut req = write_input(&dir, format, text, mode);
            req.on_invalid = option;
            let err = import(&e, &req).expect_err(&what);
            assert_eq!(err.code(), "22N05", "{what} {mode:?}: {err}");
            assert_eq!(size(&e), (0, 0), "{what} {mode:?}");
            report = report_lines(&dir, "r");
            if option == OnInvalid::Skip || report.is_empty() {
                for name in names {
                    assert!(err.to_string().contains(name), "{what} {mode:?}: {err}");
                }
            }
        }
    }
    report
}

/// A quote that is not closed ends the import at its record, whichever
/// option is set: the records after it are inside the field.
#[test]
fn a_csv_quote_that_is_not_closed_is_refused() {
    for (text, line) in [
        (":ID,s\n1,\"abc\n2,def\n3,ghi\n", 2),
        (":ID,s\n1,a\n\n2,\"b\n3,c\n", 4),
        (":ID,s\r\n1,a\r\n2,\"b\r\n", 3),
        (":ID,s\n1,\"abc", 2),
        (":ID,s\n1,\"", 2),
        (":ID,s\n1,\"a\"\"\n", 2),
    ] {
        refused_at(Format::Csv, text, "22N05", line);
        let names = [&*format!("line {line} "), "\"in\"", "quote"];
        let report = file_refused(Format::Csv, text.as_bytes(), &names);
        assert_eq!(report.len(), 1, "{text}");
        assert_eq!(report[0]["record"], line, "{text}");
    }
}

/// Text after a closing quote makes its record invalid; a quote inside an
/// unquoted field is text, and a quoted field may hold line breaks.
#[test]
fn csv_text_after_a_closing_quote_is_an_invalid_record() {
    for bad in ["\"abc\"def", "\"abc\" ", "\"abc\"\"\" ", "\"\"x"] {
        refused_at(Format::Csv, &format!(":ID,s\n1,a\n2,{bad}\n"), "22N05", 3);
        refused_at(Format::Csv, &format!(":ID,s,t\n1,{bad},x\n"), "22N05", 2);
    }
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    let text = ":ID,s\n1,a\n2,\"b\"c\n3,d\n";
    let mut req = write_input(&dir, Format::Csv, text.as_bytes(), ImportMode::FastLoad);
    req.on_invalid = OnInvalid::Skip;
    let s = import(&e, &req).unwrap();
    assert_eq!((s.nodes, s.invalid), (2, 1));
    let text = ":ID,uid:int,s\n\
                1,1, \"abc\"\n2,2,ab\"c\"d\n3,3,\"\"\"abc\"\"\"\n4,4,\"a\r\nb\"\n5,5,\"x\"";
    imports(Format::Csv, text, |e, what| {
        let want = [" \"abc\"", "ab\"c\"d", "\"abc\"", "a\r\nb", "x"];
        let got = content(e, DEFAULT_GRAPH_ID).nodes;
        assert_eq!(got.len(), want.len(), "{what}");
        for (n, want) in got.iter().zip(want) {
            assert_eq!(n.2[0], ("s".to_owned(), Value::string(want)), "{what}");
        }
    });
}

/// `""` is an empty string in a column of strings and an absent value in
/// any other; an empty field without quotes is always absent.
#[test]
fn a_quoted_empty_csv_field_is_an_empty_string() {
    let text = ":ID,uid:int,s:string,t\n1,1,\"\",\"\"\n2,2,,\n3,3,\"\",x\n";
    imports(Format::Csv, text, |e, what| {
        let got = content(e, DEFAULT_GRAPH_ID).nodes;
        let props = |i: usize| -> Vec<(&str, &Value)> {
            let p = got[i].2.iter().filter(|(k, _)| k != "uid");
            p.map(|(k, v)| (&**k, v)).collect()
        };
        let empty = Value::string("");
        assert_eq!(props(0), [("s", &empty), ("t", &empty)], "{what}");
        assert_eq!(props(1), [], "{what}");
        assert_eq!(
            props(2),
            [("s", &empty), ("t", &Value::string("x"))],
            "{what}"
        );
    });
    let types = [
        "long",
        "double",
        "boolean",
        "date",
        "localtime",
        "time",
        "localdatetime",
        "datetime",
        "point",
        "string[]",
        "long[]",
        "lpg:LIST<STRING>",
        "lpg:STRING",
        "lpg:annotated",
    ];
    for t in types {
        imports(
            Format::Csv,
            &format!(":ID,uid:int,v:{t}\n1,1,\"\"\n"),
            |e, what| {
                assert_eq!(content(e, DEFAULT_GRAPH_ID).nodes[0].2.len(), 1, "{what}");
            },
        );
    }
    imports(Format::Csv, ":ID,uid:int,:LABEL\n1,1,\"\"\n", |e, what| {
        assert!(content(e, DEFAULT_GRAPH_ID).nodes[0].1.is_empty(), "{what}");
    });
    // An identifier is a string too: the named one is stored.
    imports(Format::Csv, "k:ID,uid:int\n\"\",1\n,2\n", |e, what| {
        let got = content(e, DEFAULT_GRAPH_ID).nodes;
        assert_eq!(got[0].2[0], ("k".to_owned(), Value::string("")), "{what}");
        assert_eq!(got[1].2.len(), 1, "{what}");
    });
}

/// `""` names the node whose identifier it is; an edge field without an
/// identifier names none.
#[test]
fn an_empty_csv_identifier_names_a_node_only_in_quotes() {
    for mode in MODES {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        std::fs::write(dir.join("n"), ":ID,uid:int\n\"\",1\n2,2\n").unwrap();
        let edges = ":START_ID,:END_ID,:TYPE,eid:int\n\"\",2,R,1\n,2,R,2\n2,,R,3\n2,2,\"\",4\n";
        std::fs::write(dir.join("e"), edges).unwrap();
        let mut req = ImportRequest::csv(
            "/public/lpg",
            &dir,
            vec![InputFile::new("n")],
            vec![InputFile::new("e")],
            "r",
        );
        req.mode = mode;
        req.on_invalid = OnInvalid::Skip;
        let s = import(&e, &req).unwrap();
        assert_eq!((s.nodes, s.edges, s.invalid), (2, 1, 3), "{mode:?}");
        let c = content(&e, DEFAULT_GRAPH_ID);
        assert_eq!((c.edges[0].0, c.edges[0].1, c.edges[0].2), (1, 1, 2));
        let lines: Vec<_> = report_lines(&dir, "r")
            .iter()
            .map(|l| l["record"].clone())
            .collect();
        assert_eq!(lines, [3, 4, 5], "{mode:?}");
    }
}

/// An option of a header field that lpg does not read fails the import; the
/// options of a point are read.
#[test]
fn an_unknown_csv_header_option_is_refused() {
    for field in [
        "k:ID{id-type:long}",
        ":ID,v:long{nope=1}",
        ":ID,v:long{nope:1}",
        ":ID,v{x:y}",
        ":ID,v:IGNORE{x:y}",
        ":ID,:LABEL{x:y}",
        ":ID,v:datetime{timezone:Europe/Stockholm}",
        ":ID,p:point{sridd:7203}",
        ":ID,p:point{srid}",
        ":ID,p:point{}",
        ":ID,\"p:point{srid:7203,srid:4326}\"",
        ":ID,\"p:point{srid:7203,}\"",
        // The quotes of a header field are those of any other.
        ":ID,\"v",
        ":ID,\"v\"x",
    ] {
        let report = file_refused(Format::Csv, field.as_bytes(), &["line 1 ", "\"in\""]);
        assert!(report.is_empty(), "{field}");
        let rows = format!("{field}\n1,\n");
        file_refused(Format::Csv, rows.as_bytes(), &["line 1 ", "\"in\""]);
    }
    for (option, value, want) in [
        ("{srid:7203}", "{x:1,y:2}", "{srid: 7203, x: 1.0, y: 2.0}"),
        ("{SRID: 7203}", "{x:1,y:2}", "{srid: 7203, x: 1.0, y: 2.0}"),
        (
            "{crs:'WGS-84'}",
            "{x:1,y:2}",
            "{srid: 4326, x: 1.0, y: 2.0}",
        ),
        ("{x:5}", "{y:2}", "{srid: 7203, x: 5.0, y: 2.0}"),
    ] {
        let text = format!(":ID,uid:int,p:point{option}\n1,1,\"{value}\"\n");
        imports(Format::Csv, &text, |e, what| {
            let got = &content(e, DEFAULT_GRAPH_ID).nodes[0].2[0].1;
            assert_eq!(crate::types::lexical::lexical(got), want, "{what}");
        });
    }
}

/// The labels in the attribute that APOC writes beside the data are read,
/// whether or not the data is there.
#[test]
fn the_labels_attribute_of_a_graphml_node_is_read() {
    const KEYS: &str = r#"<graphml xmlns="http://graphml.graphdrawing.org/xmlns">
        <key id="labels" for="node" attr.name="labels"/>
        <key id="uid" for="node" attr.name="uid" attr.type="long"/><graph>"#;
    let data = |l: &str| format!("<data key=\"labels\">{l}</data>");
    let cases: [(&str, String, &[&str]); 5] = [
        (" labels=\":A:B\"", String::new(), &["A", "B"]),
        (" labels=\"A\"", String::new(), &["A"]),
        (" labels=\":A:B\"", data(":A:B"), &["A", "B"]),
        (" labels=\":A\"", data(":B"), &["A", "B"]),
        (" labels=\"\"", String::new(), &[]),
    ];
    for (attribute, data, want) in cases {
        let node = format!("<node id=\"1\"{attribute}><data key=\"uid\">1</data>{data}</node>");
        let text = format!("{KEYS}{node}</graph></graphml>");
        imports(Format::GraphMl, &text, |e, what| {
            assert_eq!(content(e, DEFAULT_GRAPH_ID).nodes[0].1, want, "{what}");
        });
        // The attribute is the node's own: the default stays out.
        let default = "attr.name=\"labels\"><default>:D</default></key>";
        let text = text.replacen("attr.name=\"labels\"/>", default, 1);
        let want: &[&str] = if want.is_empty() { &["D"] } else { want };
        imports(Format::GraphMl, &text, |e, what| {
            assert_eq!(content(e, DEFAULT_GRAPH_ID).nodes[0].1, want, "{what}");
        });
    }
}

/// A document whose root is not a `graphml` element of the GraphML
/// namespace, or of none, holds no graph that lpg reads.
#[test]
fn a_document_that_is_not_graphml_is_refused() {
    let good = graphml("", "<node id=\"2\"/>");
    let ns = "http://graphml.graphdrawing.org/xmlns";
    let prefixed = good
        .replace("</", "</g:")
        .replace("<", "<g:")
        .replace("<g:/", "</");
    for text in [
        good.replacen(ns, &format!("{ns}/graphml"), 1),
        good.replacen(ns, "urn:other", 1),
        prefixed.replacen("xmlns=", "xmlns:h=", 1),
        "<html><graph><node id=\"1\"/></graph></html>".to_owned(),
        "<!-- nothing -->".to_owned(),
        String::new(),
    ] {
        let report = file_refused(Format::GraphMl, text.as_bytes(), &["\"in\"", "root"]);
        assert!(report.is_empty(), "{text}");
    }
    let declared = format!("<?xml version=\"1.0\"?><!-- c -->{good}");
    for text in [&declared, &prefixed.replacen("xmlns=", "xmlns:g=", 1)] {
        imports(Format::GraphMl, text, |e, what| {
            assert_eq!(size(e), (2, 0), "{what}");
        });
    }
}

/// A node identifier that is neither a string nor a number is refused: the
/// node would lose it. A node without the key has none.
#[test]
fn a_json_identifier_of_another_type_is_an_invalid_line() {
    const A: &str = r#"{"type":"node","id":"1"}"#;
    for id in ["true", "null", "[1]", r#"{"a":1}"#] {
        let text = format!("{A}\n{{\"type\":\"node\",\"id\":{id}}}\n");
        refused_at(Format::JsonLines, &text, "22N05", 2);
    }
    let text = format!("{A}\n{{\"type\":\"node\",\"id\":2}}\n{{\"type\":\"node\"}}\n");
    imports(Format::JsonLines, &text, |e, what| {
        assert_eq!(size(e), (3, 0), "{what}");
    });
}

/// The dump of a graph is refused when its catalog gives one identifier two
/// names or one name two identifiers, or holds an object, and when an
/// identifier does not fit 64 bits: each lost data without notice.
#[test]
fn a_graph_dump_that_loses_data_is_refused() {
    let key = |id, name: &str| (id, TokenKind::PropertyKey, name.to_owned());
    let mut rec = Vec::new();
    record::encode(&[], &[(7, Value::Int(1)), (8, Value::Int(2))], &mut rec).unwrap();
    let good = dump_of(vec![key(7, "x"), key(8, "y")], &rec);
    let object = {
        let catalog = DumpCatalog {
            tokens: vec![key(7, "x"), key(8, "y")],
            objects: vec![directory(5, 0, "d".into())],
        };
        let mut b = Vec::new();
        let mut w = DumpWriter::new(&mut b, Scope::Graph, &catalog).unwrap();
        w.node(0, 1, &rec).unwrap();
        w.finish(&[]).unwrap();
        b
    };
    let wide = {
        let mut b = Vec::new();
        let catalog = DumpCatalog::default();
        let mut w = DumpWriter::new(&mut b, Scope::Graph, &catalog).unwrap();
        w.node(0, u64::MAX, &[0]).unwrap();
        w.finish(&[]).unwrap();
        let (at, n) = blocks_of(&b)[1];
        // The tenth byte of the identifier, after the graph's.
        assert_eq!(b[at + 5 + 10], 1);
        b[at + 5 + 10] = 3;
        let crc = crc32c::crc32c(&b[at..at + 5 + n]);
        b[at + 5 + n..at + 9 + n].copy_from_slice(&crc.to_le_bytes());
        b
    };
    for (what, bytes) in [
        (
            "one name twice",
            dump_of(vec![key(7, "x"), key(8, "x")], &rec),
        ),
        (
            "one identifier twice",
            dump_of(vec![key(7, "x"), key(8, "y"), key(8, "z")], &rec),
        ),
        ("a catalog object", object),
        ("an identifier of 65 bits", wide),
    ] {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        refused(&e, &dir, Format::Dump, &bytes, "22N05", what);
    }
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    import(&e, &write_input(&dir, Format::Dump, &good, MODES[0])).unwrap();
    assert_eq!(size(&e), (1, 0));
}

lpg_test! {
    /// Empty strings, absent properties, quotes and line breaks come back
    /// from an export in every format.
    fn empty_and_absent_values_survive_an_export(ctx) {
        const PARTS: [&str; 9] = ["", "\"", "\"\"", "\n", "\r", "\r\n", ",", "a", " "];
        const FORMATS: [Format; 4] =
            [Format::Csv, Format::JsonLines, Format::GraphMl, Format::Dump];
        for round in 0..12 {
            let mut props = |key: &str, i: i64| -> Vec<(String, Value)> {
                let mut word = || -> String {
                    (0..ctx.rng().random_range(0..4)).map(|_| pick(ctx.rng(), &PARTS)).collect()
                };
                let mut all = vec![
                    ("s".to_owned(), Value::string(&word())),
                    // Never empty: a `string` column.
                    ("t".to_owned(), Value::string(&format!("\"{}", word()))),
                    ("l".to_owned(), strings(&[&word(), &word()])),
                    // Of every type, the empty string of each kind of round.
                    ("m".to_owned(), if i % 2 == 0 { Value::Int(i) } else { Value::string("") }),
                ];
                all.retain(|_| ctx.rng().random_bool(0.6));
                if round == 0 && i < 2 {
                    // One element with an empty string, one without it.
                    all.retain(|(k, _)| k != "s");
                    all.extend((i == 0).then(|| ("s".to_owned(), Value::string(""))));
                }
                all.push((key.to_owned(), Value::Int(i)));
                all
            };
            let nodes: Vec<GenNode> = (0..6)
                .map(|i| GenNode {
                    labels: vec!["L\n\"".into(); (i % 2) as usize],
                    props: props("uid", i),
                })
                .collect();
            let edges: Vec<GenEdge> = (0..6)
                .map(|i| GenEdge {
directed: true,
                    src: i,
                    dst: 0,
                    ty: "R\n\"".into(),
                    props: props("eid", i as i64),
                })
                .collect();
            let (d, e) = crate::tx::tests::db();
            load_generated(&e, DEFAULT_GRAPH_ID, &nodes, &edges);
            let want = content(&e, DEFAULT_GRAPH_ID);
            let dir = files_dir(&d, "x");
            for format in FORMATS {
                let stem = format!("{format:?}");
                let names = export_graph(&e, DEFAULT_GRAPH_ID, format, &dir, &stem);
                for (i, mode) in MODES.into_iter().enumerate() {
                    let g = new_graph(&e, &format!("{stem}{i}"));
                    let r = format!("{stem}-{i}");
                    let path = format!("/public/{stem}{i}");
                    let mut req = request(format, &path, &dir, &names, &r);
                    req.mode = mode;
                    import(&e, &req).unwrap_or_else(|err| panic!("{r}: {err}"));
                    assert_same(&want, &content(&e, g), &r);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// rmp #460: content that an import passed over without notice.

/// An element with an undeclared prefix inside a node or edge makes it an
/// invalid record; one of a declared namespace is another tool's extension.
#[test]
fn a_graphml_element_of_an_undeclared_prefix_is_an_invalid_record() {
    const EDGE: &str = "<edge source=\"1\" target=\"1\"><data key=\"label\">R</data>";
    for inner in [
        "<foo:data key=\"a\">1</foo:data>",
        "<foo:node/>",
        "<foo:x><data key=\"a\">1</data></foo:x>",
        "<desc><foo:x>d</foo:x></desc>",
    ] {
        let node = graphml("", &format!("<node id=\"2\">{inner}</node>"));
        refused_at(Format::GraphMl, &node, "22N05", 2);
        let edge = inner.replace("\"a\"", "\"w\"");
        let edge = graphml("", &format!("{EDGE}{edge}</edge>"));
        refused_at(Format::GraphMl, &edge, "22N05", 2);
        let declared = node.replacen("<graph>", "<graph xmlns:foo=\"urn:foo\">", 1);
        imports(Format::GraphMl, &declared, |e, what| {
            assert_eq!(size(e), (2, 0), "{what}");
        });
    }
}

/// The `label` attribute that APOC writes beside the data must say the same
/// edge type. A tab or line break in an attribute is read as a space.
#[test]
fn a_graphml_label_attribute_that_is_not_the_data_is_an_invalid_record() {
    let edge = |attribute: &str, data: &str| {
        let edge = format!("<edge source=\"1\" target=\"1\"{attribute}>{data}</edge>");
        graphml("", &edge)
    };
    const R: &str = "<data key=\"label\">R</data>";
    for a in ["S", "r", "", " R", ":R"] {
        let text = edge(&format!(" label=\"{a}\""), R);
        refused_at(Format::GraphMl, &text, "22N05", 2);
    }
    // The type may come from the key's default.
    let with_default = |text: String| {
        let default = "attr.name=\"label\"><default>R</default></key>";
        text.replacen("attr.name=\"label\"/>", default, 1)
    };
    let text = with_default(edge(" label=\"S\"", ""));
    refused_at(Format::GraphMl, &text, "22N05", 2);
    let lines = "<data key=\"label\">A\nB\tC</data>";
    for (text, ty) in [
        (edge(" label=\"R\"", R), "R"),
        (with_default(edge(" label=\"R\"", "")), "R"),
        (edge(" label=\"A\nB\tC\"", lines), "A\nB\tC"),
        // The attribute of another namespace is another tool's.
        (edge(" xmlns:y=\"urn:y\" y:label=\"S\"", R), "R"),
    ] {
        imports(Format::GraphMl, &text, |e, what| {
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
            let mut types = Vec::new();
            each_edge(e, &mut tx, &g, &mut |x| {
                types.push(x.ty);
                Ok(())
            })
            .unwrap();
            tx.abort();
            assert_eq!(types, [ty], "{what}");
        });
    }
}

/// A graph-scope dump with an index and a constraint of each kind.
fn dump_with_definitions(e: &Engine, dir: &Path) -> Vec<u8> {
    use crate::index::{PropertyType, TypeSet};
    let g = new_graph(e, "defined");
    let t = |kind, name: &str| e.token(kind, name).unwrap();
    let (a, r) = (t(TokenKind::Label, "A"), t(TokenKind::EdgeType, "R"));
    let (x, y) = (
        t(TokenKind::PropertyKey, "x"),
        t(TokenKind::PropertyKey, "y"),
    );
    for (kind, entity, token, props) in [
        (SchemaKind::Range, Entity::Node, a, vec![x, y]),
        (SchemaKind::Point, Entity::Edge, r, vec![y]),
    ] {
        let ix = e.create_index(g, kind, entity, token, &props).unwrap();
        e.wait_index(ix).unwrap();
    }
    let types = TypeSet::list(PropertyType::Bytes).or(TypeSet::of(PropertyType::Integer));
    for (kind, entity, token) in [
        (SchemaKind::Unique, Entity::Edge, r),
        (SchemaKind::Exists, Entity::Node, a),
        (SchemaKind::Type(types), Entity::Node, a),
        (SchemaKind::NodeKey, Entity::Node, a),
    ] {
        e.create_constraint(g, kind, entity, token, &[x]).unwrap();
    }
    let names = export_graph(e, g, Format::Dump, dir, "defined");
    std::fs::read(dir.join(&names[0])).unwrap()
}

/// The report names each definition of a graph-scope dump that the import
/// did not create, and nothing after a failed import.
#[test]
fn the_report_names_the_definitions_of_a_graph_dump() {
    let (d, e) = crate::tx::tests::db();
    let bytes = dump_with_definitions(&e, &files_dir(&d, "x"));
    for mode in MODES {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        let s = import(&e, &write_input(&dir, Format::Dump, &bytes, mode)).unwrap();
        assert_eq!(s.invalid, 0, "{mode:?}");
        let mut got = Vec::new();
        for line in report_lines(&dir, "r") {
            assert_eq!(line["file"], "in", "{line}");
            assert_eq!(line["gqlstatus"], "01000", "{line}");
            assert_eq!(line["record"][0], 2, "{line}");
            let d = &line["definition"];
            let text = |k: &str| d[k].as_str().unwrap_or("-").to_owned();
            let props = d["properties"].to_string().replace('"', "");
            got.push(format!(
                "{} {} {} {} {props} {}",
                text("object"),
                text("kind"),
                text("entity"),
                text("label"),
                text("types")
            ));
        }
        got.sort();
        assert_eq!(
            got,
            [
                "CONSTRAINT NODE_KEY NODE A [x] -",
                "CONSTRAINT NODE_PROPERTY_EXISTENCE NODE A [x] -",
                "CONSTRAINT NODE_PROPERTY_TYPE NODE A [x] INTEGER | LIST<BYTES NOT NULL>",
                "CONSTRAINT RELATIONSHIP_PROPERTY_UNIQUENESS RELATIONSHIP R [x] -",
                "INDEX LOOKUP NODE  [] -",
                "INDEX LOOKUP RELATIONSHIP  [] -",
                "INDEX POINT RELATIONSHIP R [y] -",
                "INDEX RANGE NODE A [x,y] -",
            ],
            "{mode:?}"
        );
    }
    // A failed import passed nothing over.
    let mut req = write_input(&files_dir(&d, "y"), Format::Dump, &bytes, MODES[1]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    tx.create_node(&g, &[], &[]).unwrap();
    tx.commit().unwrap();
    req.on_invalid = OnInvalid::Skip;
    assert_eq!(import(&e, &req).unwrap_err().code(), "51N41");
    assert!(report_lines(&req.location, "r").is_empty());
}

/// A definition of a graph-scope dump that names no token of the dump
/// cannot be reported: the dump is refused, as one of a database is.
#[test]
fn a_graph_dump_whose_definitions_do_not_fit_is_refused() {
    let (d, e) = crate::tx::tests::db();
    let bytes = dump_with_definitions(&e, &files_dir(&d, "x"));
    let memory = Memory(bytes);
    let read = verify(&memory, "x", None, &|| Ok(())).unwrap();
    let mut rec = Vec::new();
    record::encode(&[], &[], &mut rec).unwrap();
    let of = |defs: &[SchemaDef]| {
        let mut b = Vec::new();
        let mut w = DumpWriter::new(&mut b, Scope::Graph, &read.catalog).unwrap();
        w.node(0, 1, &rec).unwrap();
        w.finish(defs).unwrap();
        b
    };
    let good = read.definitions.clone();
    let range = good.iter().position(|d| d.props.len() == 2).unwrap();
    let change = |f: &dyn Fn(&mut SchemaDef)| {
        let mut defs = good.clone();
        f(&mut defs[range]);
        of(&defs)
    };
    for (what, bytes) in [
        ("an unknown property", change(&|d| d.props[1] = 1 << 40)),
        ("an unknown label", change(&|d| d.token = 1 << 40)),
        ("another graph", change(&|d| d.graph = 7)),
        ("a link to nothing", change(&|d| d.link = 1 << 40)),
    ] {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        refused(&e, &dir, Format::Dump, &bytes, "22N05", what);
    }
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    import(&e, &write_input(&dir, Format::Dump, &of(&good), MODES[1])).unwrap();
    assert_eq!(size(&e), (1, 0));
}

// ---------------------------------------------------------------------------
// rmp #461: names of other namespaces, normalised attributes and repeated
// ones in a GraphML document.

/// [`imports`] of a GraphML `text`, whose nodes and edges are then `nodes`
/// and `edges`: a node is its labels and its property `a`, an edge its
/// ends (the places of its nodes), its type and its property `w`.
fn graphml_gives(text: &str, nodes: &[&str], edges: &[&str]) {
    imports(Format::GraphMl, text, |e, what| {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let of = |props: &[(String, Value)]| -> String {
            let props = props.iter().map(|(k, v)| format!(" {k}={v:?}"));
            props.collect()
        };
        let (mut ids, mut got) = (Vec::new(), Vec::new());
        each_node(e, &mut tx, &g, &mut |mut n| {
            ids.push(n.id);
            n.labels.sort();
            got.push(format!("{}{}", n.labels.join("|"), of(&n.props)));
            Ok(())
        })
        .unwrap();
        assert_eq!(got, nodes, "{what}");
        got.clear();
        each_edge(e, &mut tx, &g, &mut |x| {
            let at = |id| ids.iter().position(|i| *i == id).unwrap() + 1;
            let (from, to) = (at(x.src), at(x.dst));
            got.push(format!("{from}-{}-{to}{}", x.ty, of(&x.props)));
            Ok(())
        })
        .unwrap();
        tx.abort();
        assert_eq!(got, edges, "{what}");
    });
}

/// Only an attribute without a prefix is GraphML's; one of a declared
/// namespace is another tool's, whatever its name and its place.
#[test]
fn a_prefixed_graphml_attribute_is_not_read() {
    const R: &str = "<data key=\"label\">R</data>";
    let y = |graph: &str, body: &str| {
        graphml(graph, body).replacen("<graphml ", "<graphml xmlns:y=\"urn:y\" ", 1)
    };
    let two = "<node id=\"2\"/><node id=\"3\"/>";
    for edge in [
        "source=\"1\" target=\"2\" y:target=\"3\"",
        "y:target=\"3\" source=\"1\" target=\"2\"",
        "source=\"1\" y:source=\"3\" target=\"2\"",
        "source=\"1\" target=\"2\" y:directed=\"no\"",
    ] {
        let text = y("", &format!("{two}<edge {edge}>{R}</edge>"));
        graphml_gives(&text, &["", "", ""], &["1-R-2"]);
    }
    let edge = format!("<edge source=\"1\" target=\"2\">{R}</edge>");
    let text = y("", &format!("<node id=\"2\" y:id=\"3\"/>{edge}"));
    graphml_gives(&text, &["", ""], &["1-R-2"]);
    let data = "<data key=\"labels\">:A</data>";
    let text = y("", &format!("<node id=\"2\" y:labels=\"X\">{data}</node>"));
    graphml_gives(&text, &["", "A"], &[]);
    let data = "<data key=\"a\" y:key=\"labels\" y:type=\"INTEGER\">1</data>";
    let text = y("", &format!("<node id=\"2\">{data}</node>"));
    graphml_gives(&text, &["", " a=String(\"1\")"], &[]);
    let text = y(
        " y:edgedefault=\"undirected\"",
        &format!("<node id=\"2\"/>{edge}"),
    );
    graphml_gives(&text, &["", ""], &["1-R-2"]);
    let key = "attr.name=\"a\" y:attr.name=\"b\" y:for=\"edge\" y:attr.type=\"int\"/>";
    let text = text.replacen("attr.name=\"a\"/>", key, 1);
    let text = text.replacen("id=\"2\"/>", "id=\"2\"><data key=\"a\">1</data></node>", 1);
    graphml_gives(&text, &["", " a=String(\"1\")"], &["1-R-2"]);
}

/// A label that the attribute and the data hold is one label: a tab or line
/// break is a space in the attribute, and the data's form stays.
#[test]
fn a_normalised_graphml_label_is_the_label_of_the_data() {
    let node = |attribute: &str, data: &str| {
        let data = data.replace(
            "<list>",
            "<data key=\"labels\" lpg:type=\"LIST&lt;STRING>\">",
        );
        let node = format!("<node id=\"2\" labels=\"{attribute}\">{data}</node>");
        let ns = "<graphml xmlns:lpg=\"https://crates.io/crates/lpg/graphml\" ";
        graphml("", &node).replacen("<graphml ", ns, 1)
    };
    let data = |l: &str| format!("<data key=\"labels\">{l}</data>");
    for (attribute, data, want) in [
        (":A\nB", data(":A\nB"), "A\nB"),
        (":A\r\nB:C", data(":A\r\nB:C"), "A\nB|C"),
        (":A\tB", data("A\tB"), "A\tB"),
        (":A&#10;B", data(":A\nB"), "A\nB"),
        // In another order, with a label of its own.
        (":D:A\nB", data(":C:A\nB"), "A\nB|C|D"),
        (":A\nB", "<list>['A\\nB']</data>".to_owned(), "A\nB"),
        // Two labels, not one in two forms.
        (":A&#9;B", data(":A\nB"), "A\tB|A\nB"),
        (":A&#10;B", data(":A B"), "A\nB|A B"),
    ] {
        graphml_gives(&node(attribute, &data), &["", want], &[]);
    }
    let edge = |a: &str| {
        let edge = format!(
            "<edge source=\"1\" target=\"1\" label=\"{a}\"><data key=\"label\">A B</data></edge>"
        );
        graphml("", &edge)
    };
    graphml_gives(&edge("A\nB"), &[""], &["1-A B-1"]);
    refused_at(Format::GraphMl, &edge("A&#10;B"), "22N05", 2);
}

/// An undeclared prefix has no meaning. On a node or edge, or inside one, it
/// makes an invalid record; elsewhere it fails the import.
#[test]
fn an_undeclared_graphml_prefix_is_refused() {
    let whole = graphml("", "<node id=\"2\"/>");
    for (from, to) in [
        ("<node id=\"2\"/>", "<foo:node id=\"2\"/>"),
        ("<node id=\"2\"/>", "<foo:x><node id=\"2\"/></foo:x>"),
        ("<node id=\"2\"/>", "<desc><foo:x/></desc>"),
        ("<node id=\"2\"/>", "<y:x xmlns:y=\"urn:y\"><foo:x/></y:x>"),
        ("<graph>", "<foo:x/><graph>"),
        ("<graph>", "<graph foo:edgedefault=\"undirected\">"),
        (
            "attr.name=\"a\"/>",
            "attr.name=\"a\"><foo:default>1</foo:default></key>",
        ),
        (
            "attr.name=\"a\"/>",
            "attr.name=\"a\" lpg:type=\"INTEGER\"/>",
        ),
    ] {
        let text = whole.replacen(from, to, 1);
        assert_ne!(text, whole);
        let report = file_refused(Format::GraphMl, text.as_bytes(), &["prefix"]);
        assert!(report.is_empty(), "{text}");
    }
    const R: &str = "<data key=\"label\">R</data>";
    for body in [
        "<node id=\"2\" foo:labels=\"X\"/>".to_owned(),
        // Without its type, the value would be a string.
        "<node id=\"2\"><data key=\"a\" lpg:type=\"INTEGER\">42</data></node>".to_owned(),
        format!("<edge source=\"1\" target=\"1\" foo:target=\"2\">{R}</edge>"),
        format!("<edge source=\"1\" target=\"1\">{R}<y:x xmlns:y=\"u\"><foo:x/></y:x></edge>"),
    ] {
        refused_at(Format::GraphMl, &graphml("", &body), "22N05", 2);
    }
}

/// What an element of another namespace or a description holds is no part of
/// the graph, though its own elements may have GraphML's names.
#[test]
fn the_content_of_a_graphml_extension_is_not_read() {
    const Y: &str = "xmlns:y=\"urn:y\"";
    let data = "<data key=\"a\">1</data>";
    for (open, close) in [
        (format!("<y:x {Y}>"), "</y:x>"),
        ("<desc>".into(), "</desc>"),
    ] {
        let in_node = format!("<node id=\"2\">{open}<y>{data}</y>{data}{close}</node>");
        graphml_gives(&graphml("", &in_node), &["", ""], &[]);
        let in_graph = format!("{open}<node id=\"3\">{data}</node>{close}<node id=\"2\"/>");
        graphml_gives(&graphml("", &in_graph), &["", ""], &[]);
        // The element of another namespace does not end the key.
        let key = format!("attr.name=\"a\">{open}<default>8</default>{close}");
        let key = format!("{key}<y:key {Y}/><default>9</default></key>");
        let text = graphml("", "").replacen("attr.name=\"a\"/>", &key, 1);
        graphml_gives(&text, &[" a=String(\"9\")"], &[]);
    }
}

/// A key with two defaults, and an element with lpg's type attribute twice,
/// by two prefixes of its namespace, have no one meaning.
#[test]
fn a_repeated_graphml_default_or_type_is_refused() {
    let key = |inner: &str| {
        let key = format!("attr.name=\"a\">{inner}</key>");
        graphml("", "").replacen("attr.name=\"a\"/>", &key, 1)
    };
    const NS: &str = "https://crates.io/crates/lpg/graphml";
    let types = format!(
        "<data xmlns:k=\"{NS}\" xmlns:l=\"{NS}\" key=\"a\" k:type=\"INTEGER\" l:type=\"STRING\">1</data>"
    );
    for text in [
        key("<default>1</default><default>2</default>"),
        key("<key id=\"z\" attr.name=\"z\"/>"),
        graphml("", &format!("<node id=\"2\">{types}</node>")),
    ] {
        assert!(file_refused(Format::GraphMl, text.as_bytes(), &["GraphML"]).is_empty());
    }
}

// ---------------------------------------------------------------------------
// rmp #463: the encoding of a GraphML document.

/// `<?xml` `declaration` `?>` before a document whose node 2 has the bytes
/// `C3 A9` as its property `a`: `\u{e9}` in UTF-8, two characters in
/// ISO-8859-1.
fn declared(declaration: &str) -> String {
    let data = "<node id=\"2\"><data key=\"a\">\u{e9}</data></node>";
    format!("<?xml{declaration}?>{}", graphml("", data))
}

/// A document in UTF-8 or US-ASCII is read, whether it says so or not, with
/// a UTF-8 byte order mark or without. The export writes such a document.
#[test]
fn a_graphml_document_in_utf_8_is_read() {
    let plain = declared("").replacen("<?xml?>", "", 1);
    let mut texts = vec![plain];
    for d in [
        " version=\"1.0\"",
        " version=\"1.0\" encoding=\"UTF-8\"",
        " version='1.0' encoding='utf-8'",
        " version=\"1.0\" encoding=\"utf-8\" standalone=\"no\" ",
        "\n version = \"1.0\"\tstandalone='yes'",
        " version=\"1.1\" encoding=\"UTF-8\"",
    ] {
        texts.push(declared(d));
    }
    for text in &texts {
        for bom in ["", "\u{feff}"] {
            let text = format!("{bom}{text}");
            graphml_gives(&text, &["", " a=String(\"\u{e9}\")"], &[]);
        }
    }
    for ascii in ["US-ASCII", "us-ascii"] {
        let text = declared(&format!(" version=\"1.0\" encoding=\"{ascii}\""));
        let text = text.replace('\u{e9}', "e&#233;");
        graphml_gives(&text, &["", " a=String(\"e\u{e9}\")"], &[]);
    }

    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    import(
        &e,
        &write_input(&dir, Format::GraphMl, texts[0].as_bytes(), MODES[0]),
    )
    .unwrap();
    let files = export_graph(&e, DEFAULT_GRAPH_ID, Format::GraphMl, &dir, "out");
    assert_eq!(files.len(), 1);
    let out = std::fs::read_to_string(dir.join(&files[0])).unwrap();
    assert!(
        out.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"),
        "{out}"
    );
    graphml_gives(&out, &["", " a=String(\"\u{e9}\")"], &[]);
}

/// The text of another encoding would be read as other text: `C3 A9` is two
/// characters in ISO-8859-1. Such a document is refused, and so is one in
/// UTF-16.
#[test]
fn a_graphml_document_in_another_encoding_is_refused() {
    for encoding in [
        "ISO-8859-1",
        "iso-8859-1",
        "windows-1252",
        "Shift_JIS",
        "UTF-16",
        "UTF-7",
        "UTF-8x",
        "",
    ] {
        for bom in ["", "\u{feff}"] {
            let text = declared(&format!(" version=\"1.0\" encoding=\"{encoding}\""));
            let names = ["\"in\"", &format!("the encoding {encoding:?}")];
            let text = format!("{bom}{text}");
            assert!(file_refused(Format::GraphMl, text.as_bytes(), &names).is_empty());
        }
    }
    for text in [
        declared(" version=\"1.0\" encoding=\"UTF-16\""),
        graphml("", ""),
    ] {
        for bom in ["", "\u{feff}"] {
            let units: Vec<u16> = format!("{bom}{text}").encode_utf16().collect();
            let le: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
            let be: Vec<u8> = units.iter().flat_map(|u| u.to_be_bytes()).collect();
            for bytes in [le, be] {
                assert!(file_refused(Format::GraphMl, &bytes, &[]).is_empty());
            }
        }
    }
}

/// A declaration that is not well-formed, or not at the start, may name an
/// encoding that no reader sees.
#[test]
fn a_misplaced_or_malformed_xml_declaration_is_refused() {
    const LATIN: &str = " version=\"1.0\" encoding=\"ISO-8859-1\"";
    for d in [
        "",
        " encoding=\"UTF-8\"",
        " version=\"1.0\" encoding=ISO-8859-1",
        " version=\"1.0\" encoding",
        " version=\"1.0\" encoding=\"UTF-8",
        " version=\"1.0\" Encoding=\"ISO-8859-1\"",
        " version=\"1.0\" charset=\"ISO-8859-1\"",
        " version=\"1.0\" encoding=\"UTF-8\" encoding=\"ISO-8859-1\"",
        " version=\"1.0\" standalone=\"yes\" encoding=\"ISO-8859-1\"",
        " encoding=\"UTF-8\" version=\"1.0\"",
        " version=\"2.0\"",
        " version=\"1.\"",
        " version=\"1.0\" standalone=\"maybe\"",
    ] {
        let text = declared(d);
        assert!(file_refused(Format::GraphMl, text.as_bytes(), &["GraphML"]).is_empty());
    }
    let good = declared(LATIN);
    let declaration = format!("<?xml{LATIN}?>");
    let body = &good[declaration.len()..];
    for text in [
        format!("\n{good}"),
        format!("<!-- c -->{good}"),
        format!("\u{feff}\u{feff}{good}"),
        format!("<?xml version=\"1.0\"?>{good}"),
        good.replacen("<?xml", "<?XML", 1),
        body.replacen("<graph>", &format!("<graph>{declaration}"), 1),
        body.replacen("\u{e9}", &format!("{declaration}\u{e9}"), 1),
        format!("{body}{declaration}"),
    ] {
        assert!(file_refused(Format::GraphMl, text.as_bytes(), &["GraphML"]).is_empty());
    }
    // Other processing instructions stay ignored.
    let sheet = format!("<?xml-stylesheet href=\"s\"?>{body}<?end?>");
    graphml_gives(&sheet, &["", " a=String(\"\u{e9}\")"], &[]);
}

// ---------------------------------------------------------------------------
// rmp #464: what a GraphML document says and the import would leave out.

/// The document of [`graphml`] with `from` replaced by `to`, which must be
/// in it.
fn graphml_with(body: &str, from: &str, to: &str) -> String {
    let whole = graphml("", body);
    assert!(whole.contains(from), "{from}");
    whole.replacen(from, to, 1)
}

/// The defaults that an internal DTD subset declares would be lost. A
/// declaration without one says nothing of the graph.
#[test]
fn a_graphml_document_with_an_internal_dtd_subset_is_refused() {
    let edge = "<edge source=\"1\" target=\"1\"><data key=\"label\">R</data></edge>";
    let body = graphml("", edge);
    for subset in [
        "graphml [<!ATTLIST edge directed CDATA \"false\">]",
        "graphml [<!ATTLIST node labels CDATA \":A\">]",
        "graphml[]",
        "graphml SYSTEM \"graphml.dtd\" [ <!-- > --> ] ",
        "graphml PUBLIC \"-//G//DTD X\" 'x]' [<!ENTITY e \"]>\">]",
    ] {
        let text = format!("<!DOCTYPE {subset}>{body}");
        let names = ["\"in\"", "internal subset"];
        assert!(file_refused(Format::GraphMl, text.as_bytes(), &names).is_empty());
    }
    for plain in [
        "graphml",
        "graphml SYSTEM \"http://graphml.graphdrawing.org/dtds/1.0rc/graphml.dtd\"",
        "graphml SYSTEM 'a\"[b]>c'",
        "graphml PUBLIC \"-//GraphML//DTD graphml//EN\" \"a'[b\"",
    ] {
        let text = format!("<?xml version=\"1.0\"?>\n<!DOCTYPE {plain}>\n{body}");
        graphml_gives(&text, &[""], &["1-R-1"]);
    }
}

/// An element where GraphML has none, or that lpg does not know, holds a
/// part of the graph that would be lost, or read as a part of another.
#[test]
fn a_misplaced_or_unknown_graphml_element_is_refused() {
    const END: &str = "</graph></graphml>";
    let whole = graphml("", "");
    for (from, to) in [
        // After the root, or in another graph.
        (END, "</graph></graphml><node id=\"9\"/>"),
        (END, "</graph></graphml><graph><node id=\"9\"/></graph>"),
        (END, "</graph></graphml><graphml/>"),
        (END, "</graph><graphml><graph/></graphml></graphml>"),
        (END, "<graph edgedefault=\"undirected\"/></graph></graphml>"),
        // A graph elsewhere, and parts of one.
        (END, "<locator/></graph></graphml>"),
        (END, "</graph><locator/></graphml>"),
        (END, "<port name=\"p\"/></graph></graphml>"),
        (END, "<endpoint node=\"1\"/></graph></graphml>"),
        (END, "</graph><default>1</default></graphml>"),
        (END, "<Node id=\"2\"/></graph></graphml>"),
        (END, "<nodes><node id=\"2\"/></nodes></graph></graphml>"),
        (END, "<node/id=\"2\"></node/id=\"2\"></graph></graphml>"),
        // A comment that is not closed hides the elements up to the next.
        (END, "<!-- a <node id=\"2\"/> <!-- b --></graph></graphml>"),
        (END, "<!--><node id=\"2\"/><!-- --></graph></graphml>"),
        // The nodes and edges before a key lose its default, or take
        // another key's name.
        (
            END,
            "<key id=\"z\" attr.name=\"z\"><default>1</default></key></graph></graphml>",
        ),
        (
            END,
            "</graph><key id=\"w\" for=\"node\" attr.name=\"z\"/></graphml>",
        ),
        // The elements it names are none, and the default is lost.
        (
            "<graph>",
            "<key id=\"z\" for=\"nodes\" attr.name=\"z\"><default>1</default></key><graph>",
        ),
        ("<graph>", "<key id=\"z\" for=\"\" attr.name=\"z\"/><graph>"),
    ] {
        let text = whole.replacen(from, to, 1);
        assert_ne!(text, whole, "{from}");
        assert!(file_refused(Format::GraphMl, text.as_bytes(), &[]).is_empty());
    }
    // The data of the graph holds nothing of it.
    let data = "<data key=\"a\"><node id=\"3\"/></data><node id=\"2\"/>";
    graphml_gives(&graphml("", data), &["", ""], &[]);
    // Comments and instructions are no part of a text or of the graph.
    let node = "<!-- <node id=\"3\"/> > --><?p <node/> ?><node id=\"2\">\
                <data key=\"a\">x<!-- c -->y<?p a>b?>z<![CDATA[<&amp;]]>&#13;\r\n</data></node>";
    let want = ["", &format!(" a={:?}", Value::string("xyz<&amp;\r\n"))];
    graphml_gives(&graphml("", node), &want, &[]);
}

/// A text outside a `data` element would be lost.
#[test]
fn a_graphml_text_outside_the_data_is_refused() {
    for text in ["Ann", "<![CDATA[Ann]]>", "&#65;", "\u{a0}"] {
        for (from, to) in [
            ("</graph>", format!("{text}</graph>")),
            ("</graph>", format!("</graph>{text}")),
            ("</graphml>", format!("</graphml>{text}")),
            ("<graphml", format!("{text}<graphml")),
            ("attr.name=\"a\"/>", format!("attr.name=\"a\">{text}</key>")),
        ] {
            let text = graphml_with("", from, &to);
            assert!(file_refused(Format::GraphMl, text.as_bytes(), &[]).is_empty());
        }
        for body in [
            format!("<node id=\"2\">{text}</node>"),
            format!("<edge source=\"1\" target=\"1\"><data key=\"label\">R</data>{text}</edge>"),
        ] {
            refused_at(Format::GraphMl, &graphml("", &body), "22N05", 2);
        }
    }
    let spaced = "\r\n&#32;<node id=\"2\">\t<desc>Ann</desc>\n<y:x xmlns:y=\"urn:y\">Ann</y:x> \
                  <data key=\"a\"> 1 </data></node>\n";
    graphml_gives(&graphml("", spaced), &["", " a=String(\" 1 \")"], &[]);
}

/// GraphML's elements are in the namespace of the root, its attributes in
/// none, and lpg's namespace has one attribute, on a key and on a data. Any
/// other use of the two, and a namespace name written with references, which
/// the reader does not resolve, was taken for another tool's or for nothing.
#[test]
fn a_graphml_name_in_the_wrong_namespace_is_refused() {
    const G: &str = "http://graphml.graphdrawing.org/xmlns";
    const L: &str = "https://crates.io/crates/lpg/graphml";
    const R: &str = "<data key=\"label\">R</data>";
    let written = |ns: &str| ns.replacen("//", "&#47;/", 1);
    for body in [
        "<node id=\"2\" xmlns=\"\"/>".to_owned(),
        "<node id=\"2\"><data key=\"a\" xmlns=\"\">1</data></node>".to_owned(),
        format!("<node id=\"2\" xmlns:g=\"{G}\" g:labels=\":A\"/>"),
        format!("<edge xmlns:g=\"{G}\" g:directed=\"false\" source=\"1\" target=\"1\">{R}</edge>"),
        format!("<node id=\"2\" xmlns:l=\"{L}\" l:type=\"INTEGER\"/>"),
        format!("<node id=\"2\"><data key=\"a\" xmlns:l=\"{L}\" l:typ=\"INTEGER\">1</data></node>"),
        format!(
            "<node id=\"2\"><data key=\"a\" xmlns:l=\"{}\" l:type=\"INTEGER\">1</data></node>",
            written(L)
        ),
        format!(
            "<node id=\"2\"><g:data xmlns:g=\"{}\" key=\"a\">1</g:data></node>",
            written(G)
        ),
    ] {
        refused_at(Format::GraphMl, &graphml("", &body), "22N05", 2);
    }
    let node = "<node id=\"2\"/>";
    let default =
        format!("attr.name=\"a\"><default xmlns:l=\"{L}\" l:type=\"INTEGER\">1</default></key>");
    for text in [
        graphml_with(
            node,
            node,
            &format!("<g:node xmlns:g=\"{}\" id=\"2\"/>", written(G)),
        ),
        graphml_with(node, "<graph>", "<graph xmlns=\"\">"),
        graphml_with(node, "attr.name=\"a\"/>", &default),
        graphml_with(node, &format!(" xmlns=\"{G}\""), "").replacen(
            "<node id=\"1\"",
            &format!("<g:desc xmlns:g=\"{G}\"/><node id=\"1\""),
            1,
        ),
    ] {
        assert!(file_refused(Format::GraphMl, text.as_bytes(), &["namespace"]).is_empty());
    }
    // A prefix has the namespace of the nearest declaration.
    let nested = format!(
        "<y:node xmlns:y=\"{G}\" id=\"2\"/><y:node xmlns:y=\"urn:y\" id=\"3\"/>\
         <node xmlns=\"urn:y\" id=\"4\"/>"
    );
    graphml_gives(&graphml("", &nested), &["", ""], &[]);
}

/// The keys `labels` and `label` are those of that identifier and of that
/// name; lpg's type attribute on them is read or refused, not left out.
#[test]
fn a_graphml_label_key_is_read_as_it_is_declared() {
    let node = "<node id=\"2\"><data key=\"labels\">x</data></node>";
    let city = graphml_with(node, "attr.name=\"labels\"", "attr.name=\"city\"");
    graphml_gives(&city, &["", " city=String(\"x\")"], &[]);
    let city = city.replacen(
        "attr.name=\"city\"/>",
        "attr.name=\"city\"><default>y</default></key>",
        1,
    );
    graphml_gives(&city, &[" city=String(\"y\")", " city=String(\"x\")"], &[]);
    let edge = "<edge source=\"1\" target=\"1\"><data key=\"label\">R</data></edge>";
    let colour = graphml_with(edge, "attr.name=\"label\"", "attr.name=\"colour\"");
    refused_at(Format::GraphMl, &colour, "22N05", 2);

    let ty = "xmlns:l=\"https://crates.io/crates/lpg/graphml\" l:type=\"LIST&lt;STRING>\"";
    let list = "<node id=\"2\" labels=\"['A:B']\"><data key=\"labels\">['A:B']</data></node>";
    let typed = graphml_with(
        list,
        "attr.name=\"labels\"",
        &format!("attr.name=\"labels\" {ty}"),
    );
    graphml_gives(&typed, &["", "A:B|B']|['A"], &[]);
    let typed = typed
        .replacen("<data key=\"labels\">['A:B']</data>", "", 1)
        .replacen(
            &format!("{ty}/>"),
            &format!("{ty}><default>['C:D']</default></key>"),
            1,
        );
    let typed = typed.replacen(" labels=\"['A:B']\"", "", 1);
    graphml_gives(&typed, &["C:D", "C:D"], &[]);
    for text in [
        graphml_with(
            edge,
            "attr.name=\"label\"",
            &format!("attr.name=\"label\" {ty}"),
        ),
        graphml_with(
            edge,
            "<data key=\"label\"",
            &format!("<data key=\"label\" {ty}"),
        ),
    ] {
        refused_at(Format::GraphMl, &text, "22N05", 2);
    }
    for port in ["sourceport", "targetport"] {
        let text = graphml_with(edge, " target=", &format!(" {port}=\"p\" target="));
        refused_at(Format::GraphMl, &text, "22N05", 2);
    }
}

// rmp #465: a node identifier shared between two graphs of a document.

/// The document of [`graphml`] with node `2` and an edge `R` from `1` to
/// `2`, and after its graph a graph for each of `graphs`.
fn graphs(graphs: &[&str]) -> String {
    let own = format!("<node id=\"2\"/>{}", edge("1", "2"));
    let more: String = graphs
        .iter()
        .map(|g| format!("<graph>{g}</graph>"))
        .collect();
    graphml_with(&own, "</graphml>", &format!("{more}</graphml>"))
}

/// A GraphML edge `R` between two nodes.
fn edge(from: &str, to: &str) -> String {
    format!("<edge source=\"{from}\" target=\"{to}\"><data key=\"label\">R</data></edge>")
}

/// A GraphML node whose data has no key: an invalid record.
fn unread(id: &str) -> String {
    format!("<node id=\"{id}\"><data key=\"none\">x</data></node>")
}

/// An identifier of two graphs ends the import with either option: the
/// edges of the one graph would be stored on the node of the other. So it
/// does when one of the two nodes, or both, is an invalid record.
#[test]
fn a_node_identifier_of_two_graphs_is_refused() {
    let (n1, n3, e) = ("<node id=\"1\"/>", "<node id=\"3\"/>", edge("1", "1"));
    let nameless = "<node id=\"3\" labels=\":A::B\"/>";
    for (text, record, lines) in [
        (graphs(&[&format!("{n1}{e}")]), 4, 1),
        (graphs(&[n1]), 4, 1),
        (graphs(&[n3, "", &format!("{n1}{e}")]), 5, 1),
        (graphs(&[n3, n3]), 5, 1),
        // Of the two, the first in the document is reported.
        (graphs(&["<node id=\"2\"/><node id=\"1\"/>"]), 4, 1),
        // Invalid in the later graph, in the earlier one, and in both. The
        // fast load, whose report this is, names it for that reason too.
        (graphs(&[&format!("{}{e}", unread("1"))]), 4, 2),
        (graphs(&[&unread("3"), n3]), 5, 2),
        (graphs(&[&unread("3"), &unread("3")]), 5, 3),
        (graphs(&[n3, nameless]), 5, 2),
        // Twice in the earlier graph, valid or not.
        (graphs(&[&format!("{n3}{n3}"), n3]), 6, 2),
        (graphs(&[&format!("{}{n3}", unread("3")), n3]), 6, 3),
        // Beside the graph.
        (
            graphs(&[]).replacen("</graphml>", "<node id=\"1\"/></graphml>", 1),
            4,
            1,
        ),
    ] {
        let report = file_refused(Format::GraphMl, text.as_bytes(), &[]);
        assert_eq!(report.len(), lines, "{text}");
        let shared = report
            .iter()
            .find(|l| l["reason"].as_str().unwrap().contains("another graph"))
            .unwrap_or_else(|| panic!("{text}"));
        assert_eq!(shared["record"], record, "{text}");
        assert_eq!(shared["gqlstatus"], "22N05", "{text}");
    }
    // One that is invalid by its label, which aborts with its own code.
    for mode in MODES {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        let text = graphs(&[nameless, n3]);
        let mut req = write_input(&dir, Format::GraphMl, text.as_bytes(), mode);
        req.on_invalid = OnInvalid::Skip;
        let err = import(&e, &req).expect_err(&text);
        assert!(err.to_string().contains("another graph"), "{mode:?}: {err}");
        assert_eq!(size(&e), (0, 0), "{mode:?}");
        let report = report_lines(&dir, "r");
        assert_eq!(report.len(), 2, "{mode:?}");
        assert_eq!(report[1]["record"], 5, "{mode:?}");
    }
}

/// Graphs of distinct identifiers are one graph after the import. An
/// identifier twice in one graph is an invalid record, and is that of the
/// first node, valid or not: the edges of an invalid one are invalid (rmp
/// #466).
#[test]
fn graphs_of_distinct_node_identifiers_are_merged() {
    let more = format!(
        "<node id=\"3\"/><node id=\"4\"/>{}{}",
        edge("4", "3"),
        edge("1", "4")
    );
    let none = ["", "", "", ""];
    graphml_gives(&graphs(&[&more]), &none, &["1-R-2", "4-R-3", "1-R-4"]);
    let split = ["<node id=\"3\"/>", "<node id=\"4\"/>"];
    graphml_gives(&graphs(&split), &none, &["1-R-2"]);

    let own = format!("<node id=\"3\"/><node id=\"3\"/>{}", edge("3", "3"));
    let again = format!("{}<node id=\"3\"/>{}", unread("3"), edge("3", "3"));
    for text in [
        graphs(&[&own]),
        graphs(&[&again]),
        graphml("", &own),
        graphml("", &again),
    ] {
        // Without the nodes `3`, their edge and the second graph's.
        let (nodes, record) = match text.contains("id=\"2\"") {
            true => (2, 4),
            false => (1, 2),
        };
        let valid = u64::from(!text.contains("none"));
        let record = record + valid;
        refused_at(Format::GraphMl, &text, "22N05", record);
        for mode in MODES {
            let (d, e) = crate::tx::tests::db();
            let dir = files_dir(&d, "x");
            let mut req = write_input(&dir, Format::GraphMl, text.as_bytes(), mode);
            req.on_invalid = OnInvalid::Skip;
            let s = import(&e, &req).unwrap();
            let want = (nodes + valid, nodes - 1 + valid, 3 - 2 * valid);
            assert_eq!((s.nodes, s.edges, s.invalid), want, "{text}");
            assert_eq!(report_lines(&dir, "r")[0]["record"], record, "{text}");
        }
    }
}

/// The search for a shared identifier stays within the cap: 5 MB of
/// identifiers, half of them of invalid records, under a cap of 4 MiB.
#[test]
fn a_shared_identifier_is_found_within_the_cap() {
    const CAP: u64 = 4 << 20;
    const N: usize = 5_000;
    let id = |i: usize| format!("{i:0>1000}");
    let mut body = String::new();
    for i in 0..N {
        body.push_str(&match i % 2 {
            0 => format!("<node id=\"{}\"/>", id(i)),
            _ => unread(&id(i)),
        });
    }
    for shared in [0, 1] {
        let last = format!("<node id=\"x\"/><node id=\"{}\"/>", id(shared));
        let text = graphml_with(
            &body,
            "</graphml>",
            &format!("<graph>{last}</graph></graphml>"),
        );
        for mode in MODES {
            let (d, e) = crate::tx::tests::db_with_cap(CAP);
            let dir = files_dir(&d, "x");
            let mut req = write_input(&dir, Format::GraphMl, text.as_bytes(), mode);
            req.on_invalid = OnInvalid::Skip;
            let err = import(&e, &req).expect_err("a shared identifier");
            assert!(err.to_string().contains("another graph"), "{mode:?}: {err}");
            assert_eq!(size(&e), (0, 0), "{mode:?}");
            assert_eq!(report_lines(&dir, "r").len(), N / 2 + 1, "{mode:?}");
            let peak = e.accountant().peak();
            assert!(peak <= CAP, "{mode:?}: peak {peak}");
        }
    }
}

// rmp #466: an identifier belongs to the first record that has it.

/// A CSV import with skip of the node files `nodes` and the edge file
/// `edges` in both modes: the nodes, edges and invalid records of each.
fn csv_counts(nodes: &[&str], edges: &str, ids: IdType) -> [(u64, u64, u64); 2] {
    MODES.map(|mode| {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        let mut files = Vec::new();
        for (i, text) in nodes.iter().enumerate() {
            std::fs::write(dir.join(format!("n{i}")), text).unwrap();
            files.push(InputFile::new(&format!("n{i}")));
        }
        std::fs::write(dir.join("e"), edges).unwrap();
        let mut req =
            ImportRequest::csv("/public/lpg", &dir, files, vec![InputFile::new("e")], "r");
        req.mode = mode;
        req.on_invalid = OnInvalid::Skip;
        req.id_type = ids;
        let s = import(&e, &req).unwrap();
        assert_eq!(size(&e), (s.nodes, s.edges), "{nodes:?} {mode:?}");
        (s.nodes, s.edges, s.invalid)
    })
}

/// A later node does not take the identifier, and with it the edges, of an
/// invalid CSV record, whatever is wrong with that record; it does take one
/// that the record does not show or that another id space has.
#[test]
fn an_unreadable_csv_node_keeps_its_identifier() {
    const E: &str = ":START_ID,:END_ID,:TYPE\n1,2,LIVES\n";
    let paris = "id:ID,name\n1,paris\n";
    let list = ":LABEL:lpg:LIST<STRING>";
    for first in [
        "id:ID,a:int\n1,x\n2,2\n",
        "a:int,id:ID\nx,1\n2,2\n",
        "id:ID,:LABEL\n1,A;;B\n2,A\n",
        &format!("id:ID,{list}\n1,A\n2,['A']\n"),
        &format!("{list},id:ID\nA,1\n['A'],2\n"),
        "id:ID,a\n1,x,y\n2,b\n",
        "id:ID,a\n1\n2,b\n",
        "id:ID,a\n1,\"x\"y\n2,b\n",
        "a,id:ID\n\"x\"y,1\nb,2\n",
    ] {
        let got = csv_counts(&[first, paris], E, IdType::String);
        assert_eq!(got, [(1, 0, 3); 2], "{first}");
    }
    // As integers, two spellings are one identifier.
    let text = "id:ID,a\n01,x,y\n2,b\n";
    let got = csv_counts(&[text, paris], E, IdType::Integer);
    assert_eq!(got, [(1, 0, 3); 2]);
    let got = csv_counts(&[text, paris], E, IdType::String);
    assert_eq!(got, [(2, 1, 1); 2]);
    for first in ["id:ID,a\n\"1\"x,b\n2,b\n", "id:ID,a\n,x,y\n2,b\n"] {
        let got = csv_counts(&[first, paris], E, IdType::String);
        assert_eq!(got, [(2, 1, 1); 2], "{first}");
    }
    let spaces = ["id:ID(P),a:int\n1,x\n2,2\n", "id:ID(C),name\n1,paris\n"];
    for (start, want) in [("P", (2, 0, 2)), ("C", (2, 1, 1))] {
        let edges = format!(":START_ID({start}),:END_ID(P),:TYPE\n1,2,LIVES\n");
        assert_eq!(csv_counts(&spaces, &edges, IdType::String), [want; 2]);
    }
}

/// The same for a JSON line: only one that says once that it is a node, and
/// once which, takes an identifier.
#[test]
fn an_unreadable_json_node_keeps_its_identifier() {
    let rest = concat!(
        "{\"type\":\"node\",\"id\":\"1\"}\n",
        "{\"type\":\"node\",\"id\":\"2\"}\n",
        "{\"type\":\"relationship\",\"label\":\"R\",",
        "\"start\":{\"id\":\"1\"},\"end\":{\"id\":\"2\"}}\n"
    );
    let wide = "123456789012345678901234567890";
    for (first, takes) in [
        (r#"{"type":"node","id":"1","labels":"A"}"#.to_owned(), true),
        (r#"{"type":"node","id":1,"labels":[""]}"#.into(), true),
        (r#"{"type":"node","id":"1","name":"x"}"#.into(), true),
        (
            r#"{"type":"node","id":"1","labels":[],"labels":[]}"#.into(),
            true,
        ),
        (
            r#"{"properties":{"id":"2","id":"3","type":"x"},"\u0069d" : "\u0031", "type" :"node"}"#
                .into(),
            true,
        ),
        (
            format!(r#"{{"type":"node","properties":{{"a":[{wide},"],}}"]}},"id":"1"}}"#),
            true,
        ),
        (r#"{"type":"node","id":"1","id":"1"}"#.into(), false),
        (r#"{"type":"node","type":"node","id":"1"}"#.into(), false),
        (
            r#"{"type":"relationship","id":"1","id2":1,"id2":1}"#.into(),
            false,
        ),
        (r#"{"id":"1","labels":[]}"#.into(), false),
        (r#"{"type":"node","id":["1"]}"#.into(), false),
        (format!(r#"{{"type":"node","id":{wide}}}"#), false),
        (r#"{"type":"node","id":"1","#.into(), false),
    ] {
        for mode in MODES {
            let (d, e) = crate::tx::tests::db();
            let dir = files_dir(&d, "x");
            let text = format!("{first}\n{rest}");
            let mut req = write_input(&dir, Format::JsonLines, text.as_bytes(), mode);
            req.on_invalid = OnInvalid::Skip;
            let s = import(&e, &req).unwrap();
            let want = if takes { (1, 0, 3) } else { (2, 1, 1) };
            assert_eq!((s.nodes, s.edges, s.invalid), want, "{first} {mode:?}");
        }
    }
}

/// How a drawn node record is written: valid, invalid with an identifier
/// that can be read, or invalid without one.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Drawn {
    Valid,
    Bad(usize),
    NoId,
}

/// A drawn node: its `uid`, its file, graph and id space, its identifier,
/// and the value of the unique property `u`.
#[derive(Debug, Clone)]
struct DrawnNode {
    uid: i64,
    part: usize,
    id: Option<u64>,
    how: Drawn,
    u: Option<u64>,
}

/// A drawn edge: its ends as (part, identifier), whether it is valid but for
/// them, and whether it is directed.
#[derive(Debug, Clone)]
struct DrawnEdge {
    eid: i64,
    ends: [(usize, u64); 2],
    valid: bool,
    directed: bool,
}

/// What TS-26 says of the drawn records, with skip: the `uid`s of the nodes
/// stored, the edges stored by `eid`, the `uid`s of their ends ([`ends`]) and
/// their direction, and the number of invalid records; `None` if two graphs share an identifier.
/// `space` gives the id space of a part.
type Stored466 = (Vec<i64>, Vec<(i64, i64, i64, bool)>, u64);
fn expected(
    nodes: &[DrawnNode],
    edges: &[DrawnEdge],
    space: impl Fn(usize) -> usize,
    shared: bool,
) -> Option<Stored466> {
    let mut owners = std::collections::HashMap::new();
    let mut taken = std::collections::HashSet::new();
    let (mut stored, mut linked, mut invalid) = (Vec::new(), Vec::new(), 0);
    for n in nodes {
        let key =
            n.id.filter(|_| n.how != Drawn::NoId)
                .map(|i| (space(n.part), i));
        if let Some((part, _)) = key.and_then(|k| owners.get(&k)) {
            if shared && *part != n.part {
                return None;
            }
            invalid += 1;
            continue;
        }
        let ok = n.how == Drawn::Valid && n.u.is_none_or(|u| taken.insert(u));
        if ok {
            stored.push(n.uid);
        } else {
            invalid += 1;
        }
        if let Some(k) = key {
            owners.insert(k, (n.part, ok.then_some(n.uid)));
        }
    }
    for e in edges {
        let [a, b] = e
            .ends
            .map(|(part, id)| owners.get(&(space(part), id)).and_then(|o| o.1));
        match (a, b) {
            (Some(a), Some(b)) if e.valid => {
                let (a, b) = super::ends(a, b, e.directed);
                linked.push((e.eid, a, b, e.directed));
            }
            _ => invalid += 1,
        }
    }
    stored.sort_unstable();
    linked.sort_unstable();
    Some((stored, linked, invalid))
}

/// The drawn records as node files `n0` to `n2` and an edge file for each
/// pair of them, in the id spaces `spaces`.
fn drawn_csv(
    dir: &Path,
    nodes: &[DrawnNode],
    edges: &[DrawnEdge],
    spaces: [&str; 3],
    ids: IdType,
) -> ImportRequest {
    // Two spellings of one integer.
    let id = |i: u64, n: i64| match ids {
        IdType::Integer if n % 2 == 0 => format!("0{i}"),
        _ => i.to_string(),
    };
    let of = |s: &str| match s {
        "" => String::new(),
        s => format!("({s})"),
    };
    let (mut node_files, mut edge_files) = (Vec::new(), Vec::new());
    for part in 0..3 {
        // The identifier before the other columns, or between them.
        let first = part != 1;
        let mut text = match first {
            true => format!(":ID{},:LABEL,uid:int,u:int,s\n", of(spaces[part])),
            false => format!(":LABEL,uid:int,:ID{},u:int,s\n", of(spaces[part])),
        };
        for n in nodes.iter().filter(|n| n.part == part) {
            let mut key = n.id.map_or(String::new(), |i| id(i, n.uid));
            let (mut labels, mut u) = ("U", n.u.map_or(String::new(), |u| u.to_string()));
            let mut s = "s";
            match n.how {
                Drawn::Valid => {}
                Drawn::Bad(0) => labels = "A;;B",
                Drawn::Bad(1) => u = "x".into(),
                Drawn::Bad(2) => s = "s,more",
                Drawn::Bad(_) => s = "\"s\"t",
                Drawn::NoId => key = format!("\"{key}\"t"),
            }
            text.push_str(&match first {
                true => format!("{key},{labels},{},{u},{s}\n", n.uid),
                false => format!("{labels},{},{key},{u},{s}\n", n.uid),
            });
        }
        std::fs::write(dir.join(format!("n{part}")), text).unwrap();
        node_files.push(InputFile::new(&format!("n{part}")));
        for to in 0..3 {
            let name = format!("e{part}{to}");
            let (from, end) = (of(spaces[part]), of(spaces[to]));
            let mut text =
                format!(":START_ID{from},:END_ID{end},:TYPE,eid:int,:DIRECTED:lpg:BOOLEAN\n");
            for e in edges {
                if [e.ends[0].0, e.ends[1].0] == [part, to] {
                    let [a, b] = [0, 1].map(|i| id(e.ends[i].1, e.eid + i as i64));
                    let more = if e.valid { "" } else { ",more" };
                    let directed = if e.directed { "" } else { "FALSE" };
                    text.push_str(&format!("{a},{b},R,{},{directed}{more}\n", e.eid));
                }
            }
            std::fs::write(dir.join(&name), text).unwrap();
            edge_files.push(InputFile::new(&name));
        }
    }
    let mut req = ImportRequest::csv("", dir, node_files, edge_files, "");
    req.id_type = ids;
    req
}

/// The drawn records as JSON lines, the edges among the nodes.
fn drawn_json(nodes: &[DrawnNode], edges: &[DrawnEdge]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for n in nodes {
        let id = n.id.map_or(String::new(), |i| format!(",\"id\":\"{i}\""));
        let u = n.u.map_or(String::new(), |u| format!(",\"u\":{u}"));
        let (label, more, props) = match n.how {
            Drawn::Valid => ("U", "", ""),
            Drawn::Bad(0) => ("", "", ""),
            Drawn::Bad(1) => ("U", ",\"more\":1", ""),
            Drawn::Bad(2) => ("U", "", ",\"a\":1,\"a\":1"),
            Drawn::Bad(_) => ("U", "", ",\"a\":99999999999999999999"),
            Drawn::NoId => ("U", ",\"id\":\"1\",\"id\":\"1\"", ""),
        };
        lines.push(format!(
            "{{\"type\":\"node\"{id},\"labels\":[\"{label}\"],\
             \"properties\":{{\"uid\":{}{u}{props}}}{more}}}\n",
            n.uid
        ));
    }
    for (i, e) in edges.iter().enumerate() {
        let [a, b] = [e.ends[0].1, e.ends[1].1];
        // The identifier of an invalid edge is not that of a node.
        let more = if e.valid {
            ""
        } else {
            ",\"more\":1,\"more\":1"
        };
        let more = match e.directed {
            true => more.to_owned(),
            false => format!(",\"directed\":false{more}"),
        };
        let line = format!(
            "{{\"type\":\"relationship\",\"id\":\"{b}\",\"label\":\"R\",\
             \"start\":{{\"id\":\"{a}\"}},\"end\":{{\"id\":\"{b}\"}},\
             \"properties\":{{\"eid\":{}}}{more}}}\n",
            e.eid
        );
        lines.insert((i * 7) % (lines.len() + 1), line);
    }
    lines.concat()
}

/// The drawn records as a GraphML document with a graph for each part.
fn drawn_graphml(nodes: &[DrawnNode], edges: &[DrawnEdge]) -> String {
    let mut text = String::from(
        "<graphml><key id=\"uid\" for=\"node\" attr.name=\"uid\" attr.type=\"long\"/>\
         <key id=\"u\" for=\"node\" attr.name=\"u\" attr.type=\"long\"/>\
         <key id=\"eid\" for=\"edge\" attr.name=\"eid\" attr.type=\"long\"/>\
         <key id=\"label\" for=\"edge\" attr.name=\"label\"/>",
    );
    for part in 0..3 {
        text.push_str("<graph>");
        for e in edges.iter().filter(|e| e.ends[0].0 == part) {
            let more = match (e.valid, e.directed) {
                (false, _) => " directed=\"no\"",
                (true, false) => " directed=\"false\"",
                (true, true) => "",
            };
            text.push_str(&format!(
                "<edge source=\"{}\" target=\"{}\"{more}><data key=\"label\">R</data>\
                 <data key=\"eid\">{}</data></edge>",
                e.ends[0].1, e.ends[1].1, e.eid
            ));
        }
        for n in nodes.iter().filter(|n| n.part == part) {
            // A GraphML node of an unreadable identifier has none.
            let id = n.id.filter(|_| n.how != Drawn::NoId);
            let id = id.map_or(String::new(), |i| format!(" id=\"{i}\""));
            let u =
                n.u.map_or(String::new(), |u| format!("<data key=\"u\">{u}</data>"));
            let (label, more) = match n.how {
                Drawn::Valid => (":U", ""),
                Drawn::Bad(0) => (":A::B", ""),
                Drawn::Bad(1) => (":U", "<data key=\"uid\">1</data>"),
                Drawn::Bad(_) | Drawn::NoId => (":U", "<data key=\"none\">1</data>"),
            };
            text.push_str(&format!(
                "<node{id} labels=\"{label}\"><data key=\"uid\">{}</data>{u}{more}</node>",
                n.uid
            ));
        }
        text.push_str("</graph>");
    }
    text + "</graphml>"
}

lpg_test! {
    /// rmp #466: both import modes store the same nodes and edges of drawn
    /// inputs and report as many invalid records, those that TS-26 states:
    /// identifiers repeated in one file or graph and in several, in one id
    /// space and in several, by valid and by invalid records.
    fn both_modes_skip_the_same_drawn_records(ctx) {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        let label = e.token(TokenKind::Label, "U").unwrap();
        let key = e.token(TokenKind::PropertyKey, "u").unwrap();
        let (mut refused, mut stored) = (0, [0, 0]);
        for round in 0..60 {
            let rng = ctx.rng();
            let format = TEXT_FORMATS[round % 3];
            let count = rng.random_range(1..30);
            // Few identifiers repeat often; many seldom.
            let pool = rng.random_range(2..40u64);
            let apart = rng.random_bool(0.7);
            let mut nodes: Vec<DrawnNode> = (0..count)
                .map(|uid| {
                    let part = rng.random_range(0..3usize);
                    // Most GraphML documents have distinct identifiers in
                    // their graphs: the others are refused.
                    let base = if apart { 100 * part as u64 } else { 0 };
                    let some = rng.random_bool(0.95);
                    DrawnNode {
                        uid,
                        part,
                        id: some.then(|| base + rng.random_range(1..pool)),
                        how: match rng.random_range(0..10) {
                            0..=6 => Drawn::Valid,
                            7 | 8 => Drawn::Bad(rng.random_range(0..4)),
                            _ => Drawn::NoId,
                        },
                        u: rng.random_bool(0.4).then(|| rng.random_range(0..20)),
                    }
                })
                .collect();
            // One round of each outcome holds for every seed, added after its
            // draws: round 2, GraphML, repeats an identifier in two graphs;
            // round 0, CSV, has a directed and an undirected edge between two
            // valid nodes of identifiers that no other node draws.
            let fixed: &[(usize, u64)] = match round {
                0 => &[(0, 1000), (0, 1001)],
                2 => &[(0, 1), (1, 1)],
                _ => &[],
            };
            nodes.extend((count..).zip(fixed).map(|(uid, &(part, id))| DrawnNode {
                uid,
                part,
                id: Some(id),
                how: Drawn::Valid,
                u: None,
            }));
            nodes.sort_by_key(|n| n.part);
            let mut edges: Vec<DrawnEdge> = (0..40)
                .map(|eid| DrawnEdge {
                    eid,
                    ends: [0, 1].map(|_| {
                        let part = rng.random_range(0..3usize);
                        let base = if apart { 100 * part as u64 } else { 0 };
                        (part, base + rng.random_range(1..=pool))
                    }),
                    valid: rng.random_bool(0.9),
                    directed: rng.random_bool(0.6),
                })
                .collect();
            if round == 0 {
                for (eid, directed) in [(40, true), (41, false)] {
                    edges.push(DrawnEdge {
                        eid,
                        ends: [(0, 1001), (0, 1000)],
                        valid: true,
                        directed,
                    });
                }
            }
            let spaces = pick(rng, &[["", "", ""], ["P", "C", "P"], ["", "P", "C"]]);
            let ids = pick(rng, &[IdType::String, IdType::Integer]);
            let place = |part: usize| match format {
                Format::Csv => spaces.iter().position(|s| *s == spaces[part]).unwrap(),
                _ => 0,
            };
            let want = expected(&nodes, &edges, place, format == Format::GraphMl);
            match &want {
                None => refused += 1,
                Some(w) => w.1.iter().for_each(|e| stored[usize::from(e.3)] += 1),
            }
            for (i, mode) in MODES.into_iter().enumerate() {
                let name = format!("g{round}m{i}");
                let g = new_graph(&e, &name);
                e.create_constraint(g, SchemaKind::Unique, Entity::Node, label, &[key])
                    .unwrap();
                let mut req = match format {
                    Format::Csv => drawn_csv(&dir, &nodes, &edges, spaces, ids),
                    Format::GraphMl => {
                        let text = drawn_graphml(&nodes, &edges);
                        write_input(&dir, format, text.as_bytes(), mode)
                    }
                    f => write_input(&dir, f, drawn_json(&nodes, &edges).as_bytes(), mode),
                };
                req.target = ImportTarget::Graph(format!("/public/{name}"));
                req.report = format!("{name}.report");
                req.mode = mode;
                req.on_invalid = OnInvalid::Skip;
                let what = format!(
                    "round {round} of seed {} {format:?} {mode:?} {spaces:?} {ids:?}\n{nodes:?}\n{edges:?}",
                    ctx.seed_text()
                );
                let got = import(&e, &req);
                let c = content(&e, g);
                let Some((want_nodes, want_edges, invalid)) = &want else {
                    let err = got.expect_err(&what).to_string();
                    assert!(err.contains("another graph"), "{err}: {what}");
                    assert!(c.nodes.is_empty(), "{what}");
                    continue;
                };
                let s = got.unwrap_or_else(|err| panic!("{err}: {what}"));
                let c_nodes: Vec<i64> = c.nodes.iter().map(|n| n.0).collect();
                let c_edges: Vec<(i64, i64, i64, bool)> =
                    c.edges.iter().map(|e| (e.0, e.1, e.2, e.5)).collect();
                assert_eq!((&c_nodes, &c_edges), (want_nodes, want_edges), "{what}");
                assert_eq!(s.invalid, *invalid, "{what}");
                let lines = report_lines(&dir, &format!("{name}.report"));
                assert_eq!(lines.len() as u64, *invalid, "{what}");
            }
        }
        // The rounds held both outcomes, and edges of both kinds.
        assert!(
            refused > 0 && stored[0] > 0 && stored[1] > 0,
            "{refused} refused, {stored:?} undirected and directed edges"
        );
    }
}
