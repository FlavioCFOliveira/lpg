//! Tests of the closed graph type of an import's target (rmp #430; TS-17
//! "Closed graph types", TS-26 Invalid records): an import stores exactly
//! the elements that `INSERT` accepts, in both modes and from every format.

use std::collections::BTreeSet;

use super::super::dump::{Memory, verify};
use super::robust::with_catalog;
use super::*;
use crate::index::{Entity, SchemaKind};
use crate::ops::bulk::import::{SPILLED, graph_at};
use crate::query::exec::Params;
use crate::query::exec::tests::support::{rows, rows_in};
use crate::test_support::{TestContext, lpg_test};

const MODES: [ImportMode; 2] = [ImportMode::Transactional, ImportMode::FastLoad];
const FORMATS: [Format; 4] = [
    Format::Dump,
    Format::Csv,
    Format::JsonLines,
    Format::GraphMl,
];

/// The closed type of the tests.
const TYPE: &str = "{(a:A {uid INT, x INT}), (b:B {uid INT, s STRING}), \
                    (a)-[:K {eid INT, w INT}]->(b)}";

/// Two nodes and an edge that [`TYPE`] describes, one node without a
/// property that its type declares.
const BASE: &str = "(a:A {uid: 1, x: 1})-[:K {eid: 1, w: 1}]->(b:B {uid: 2})";

/// Elements beside [`BASE`], one of which [`TYPE`] refuses, and the statuses
/// of the invalid records of an import that skips them.
const REFUSED: [(&str, &str, &[&str]); 11] = [
    ("a label of no type", "(:C {uid: 9})", &["G2000"]),
    ("a label set of no type", "(:A&B {uid: 9})", &["G2000"]),
    ("no labels", "({uid: 9})", &["G2000"]),
    (
        "an undeclared node property",
        "(:A {uid: 9, z: 1})",
        &["G2000"],
    ),
    (
        "a node property of another type",
        "(:A {uid: 9, x: 't'})",
        &["G2000"],
    ),
    (
        "an edge of a refused node",
        "(a)-[:K {eid: 9}]->(:B {uid: 9, s: 1})",
        &["G2000", "22N05"],
    ),
    (
        "an edge label of no type",
        "(a)-[:L {eid: 9}]->(b)",
        &["G2000"],
    ),
    (
        "the endpoints reversed",
        "(b)-[:K {eid: 9}]->(a)",
        &["G2000"],
    ),
    (
        "the source type at both ends",
        "(a)-[:K {eid: 9}]->(a)",
        &["G2000"],
    ),
    (
        "an undeclared edge property",
        "(a)-[:K {eid: 9, z: 1}]->(b)",
        &["G2000"],
    ),
    (
        "an edge property of another type",
        "(a)-[:K {eid: 9, w: 't'}]->(b)",
        &["G2000"],
    ),
];

/// Creates graph `name` of type `ty` (`ANY` or an inline type); its
/// identifier.
fn graph(e: &Engine, name: &str, ty: &str) -> u64 {
    rows(e, &format!("CREATE GRAPH /public/{name} {ty}"));
    graph_at(e, &format!("/public/{name}")).unwrap().0
}

/// Runs `text` in a transaction of its own; the GQLSTATUS of its failure.
fn run(e: &Engine, text: &str) -> Result<(), String> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    match rows_in(&mut tx, text, &Params::new()) {
        Ok(_) => {
            tx.commit().unwrap();
            Ok(())
        }
        Err(err) => {
            tx.abort();
            Err(err.code().to_owned())
        }
    }
}

/// The request importing `names` into `/public/<to>`.
fn into(
    to: &str,
    format: Format,
    dir: &Path,
    names: &[String],
    mode: ImportMode,
    on: OnInvalid,
) -> ImportRequest {
    let _ = std::fs::remove_file(dir.join("r"));
    let mut req = request(format, &format!("/public/{to}"), dir, names, "r");
    req.mode = mode;
    req.on_invalid = on;
    req
}

/// The statuses of the invalid records in report `r` of `dir`, sorted, the
/// G2000 ones checked to name the graph type.
fn statuses(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = report_lines(dir, "r")
        .iter()
        .filter(|l| l.get("definition").is_none())
        .map(|l| {
            let (code, reason) = (l["gqlstatus"].as_str(), l["reason"].as_str());
            assert_eq!(
                code == Some("G2000"),
                reason.unwrap().starts_with("graph type violation"),
                "{l}"
            );
            code.unwrap().to_owned()
        })
        .collect();
    v.sort_unstable();
    v
}

fn sorted(codes: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = codes.iter().map(|c| (*c).to_owned()).collect();
    v.sort_unstable();
    v
}

/// rmp #430 acceptance: in each mode and from each format, a file with one
/// element that the closed type refuses, as `INSERT` refuses it, fails with
/// G2000 and leaves the graph empty; with skip, the element is reported and
/// the rest is loaded; the same file goes whole into a graph of an open
/// type.
#[test]
fn an_element_the_type_refuses_is_an_invalid_record() {
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    let base = graph(&e, "base", TYPE);
    run(&e, &format!("USE /public/base INSERT {BASE}")).unwrap();
    let base = content(&e, base);
    for (i, (what, extra, codes)) in REFUSED.into_iter().enumerate() {
        let insert = |g: &str| run(&e, &format!("USE /public/{g} INSERT {BASE}, {extra}"));
        let src = graph(&e, &format!("src{i}"), "ANY");
        insert(&format!("src{i}")).unwrap();
        let all = content(&e, src);
        graph(&e, &format!("stmt{i}"), TYPE);
        assert_eq!(insert(&format!("stmt{i}")), Err("G2000".into()), "{what}");
        for (j, format) in FORMATS.into_iter().enumerate() {
            let names = export_graph(&e, src, format, &dir, &format!("f{i}{j}"));
            for (k, mode) in MODES.into_iter().enumerate() {
                let what = format!("{what}: {format:?} {mode:?}");
                let closed = format!("closed{i}x{j}x{k}");
                let g = graph(&e, &closed, TYPE);
                let req = into(&closed, format, &dir, &names, mode, OnInvalid::Abort);
                let err = import(&e, &req).expect_err(&what);
                assert_eq!(err.code(), "G2000", "{what}: {err}");
                assert_eq!(statuses(&dir), ["G2000"], "{what}");
                let left = content(&e, g);
                assert!(left.nodes.is_empty() && left.edges.is_empty(), "{what}");

                let req = into(&closed, format, &dir, &names, mode, OnInvalid::Skip);
                let s = import(&e, &req).unwrap_or_else(|err| panic!("{what}: {err}"));
                assert_eq!(
                    (s.nodes, s.edges, s.invalid),
                    (2, 1, codes.len() as u64),
                    "{what}"
                );
                assert_eq!(statuses(&dir), sorted(codes), "{what}");
                assert_same(&base, &content(&e, g), &what);

                let open = format!("open{i}x{j}x{k}");
                let g = graph(&e, &open, "ANY");
                let req = into(&open, format, &dir, &names, mode, OnInvalid::Abort);
                let s = import(&e, &req).unwrap_or_else(|err| panic!("{what}: {err}"));
                assert_eq!(s.invalid, 0, "{what}");
                assert_same(&all, &content(&e, g), &what);
            }
        }
    }
    assert_intact(&e, "refused elements");
}

/// rmp #555: a record without a property that its closed type needs (`NOT
/// NULL`) is refused, as `INSERT` refuses it.
#[test]
fn a_record_without_a_needed_property_is_invalid() {
    let ty = "{(a:A {uid INT, x INT NOT NULL}), (b:B {uid INT, x INT}), \
              (a)-[:K {eid INT, w INT NOT NULL}]->(b)}";
    let whole = "(a:A {uid: 1, x: 1})-[:K {eid: 1, w: 1}]->(b:B {uid: 2})";
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    let base = graph(&e, "base", ty);
    run(&e, &format!("USE /public/base INSERT {whole}")).unwrap();
    let base = content(&e, base);
    for (i, extra) in ["(:A {uid: 9})", "(a)-[:K {eid: 9}]->(b)"]
        .iter()
        .enumerate()
    {
        let refused = format!("USE /public/base INSERT {whole}, {extra}");
        assert_eq!(run(&e, &refused), Err("G2000".into()), "{extra}");
        let src = graph(&e, &format!("src{i}"), "ANY");
        run(&e, &format!("USE /public/src{i} INSERT {whole}, {extra}")).unwrap();
        for (j, format) in FORMATS.into_iter().enumerate() {
            let names = export_graph(&e, src, format, &dir, &format!("f{i}{j}"));
            for (k, mode) in MODES.into_iter().enumerate() {
                let what = format!("{extra}: {format:?} {mode:?}");
                let to = format!("to{i}x{j}x{k}");
                let g = graph(&e, &to, ty);
                let req = into(&to, format, &dir, &names, mode, OnInvalid::Abort);
                let err = import(&e, &req).expect_err(&what);
                assert_eq!(err.code(), "G2000", "{what}: {err}");
                let req = into(&to, format, &dir, &names, mode, OnInvalid::Skip);
                let s = import(&e, &req).unwrap_or_else(|err| panic!("{what}: {err}"));
                assert_eq!((s.nodes, s.edges, s.invalid), (2, 1, 1), "{what}");
                assert_eq!(statuses(&dir), ["G2000"], "{what}");
                assert_same(&base, &content(&e, g), &what);
            }
        }
    }
}

/// rmp #430 acceptance: a database dump whose records do not match the type
/// that the dump gives their graph fails with G2000 and leaves that graph
/// empty; with skip, they are reported and the rest is loaded. The dump
/// whose graph is open is imported whole. The cases take turns between the
/// default graph, which the import retypes, and a graph it creates.
#[test]
fn a_database_dump_is_checked_against_the_types_it_brings() {
    for (i, (what, extra, codes)) in REFUSED.into_iter().enumerate() {
        let name = ["g", "lpg"][i % 2];
        let what = format!("{what}: {name}");
        let (sd, src) = crate::tx::tests::db();
        rows(&src, &format!("CREATE GRAPH TYPE /public/t {TYPE}"));
        rows(&src, "CREATE GRAPH /public/g ANY");
        run(&src, &format!("USE /public/{name} INSERT {BASE}, {extra}")).unwrap();
        let all = content(&src, graph_at(&src, &format!("/public/{name}")).unwrap().0);
        let dir = files_dir(&sd, "x");
        export::stored(&src, Stored::Database, Format::Dump, &dir, &["db"], &allow).unwrap();
        let open = std::fs::read(dir.join("db")).unwrap();
        let closed = {
            let file = Memory(open.clone());
            let dump = verify(&file, "open", None, &|| Ok(())).unwrap();
            let mut c = dump.catalog.clone();
            let t = c.objects.iter().find(|o| o.name == "t").unwrap().id;
            let g = c.objects.iter_mut().find(|o| o.name == name).unwrap();
            g.graph_type = t;
            with_catalog(&open, &c, &dump.definitions)
        };
        let load = |b: &[u8], on| {
            let (d, e) = crate::tx::tests::db();
            let dir = files_dir(&d, "x");
            std::fs::write(dir.join("m"), b).unwrap();
            let mut req = ImportRequest::new(Format::Dump, ImportTarget::Database, &dir, "m", "r");
            req.on_invalid = on;
            let r = import(&e, &req);
            let g = graph_at(&e, &format!("/public/{name}")).unwrap().0;
            let c = content(&e, g);
            assert_intact(&e, &what);
            (r, c, statuses(&dir), (d, e))
        };
        let (r, c, report, _) = load(&closed, OnInvalid::Abort);
        assert_eq!(r.expect_err(&what).code(), "G2000", "{what}");
        assert!(c.nodes.is_empty() && c.edges.is_empty(), "{what}");
        assert_eq!(report, ["G2000"], "{what}");
        let (r, c, report, (_d, e)) = load(&closed, OnInvalid::Skip);
        let s = r.unwrap_or_else(|err| panic!("{what}: {err}"));
        assert_eq!(
            (s.nodes, s.edges, s.invalid),
            (2, 1, codes.len() as u64),
            "{what}"
        );
        assert_eq!(report, sorted(codes), "{what}");
        let base = graph(&e, "base", "TYPED /public/t");
        run(&e, &format!("USE /public/base INSERT {BASE}")).unwrap();
        assert_same(&c, &content(&e, base), &what);
        let (r, c, report, _) = load(&open, OnInvalid::Abort);
        r.unwrap_or_else(|err| panic!("{what}: {err}"));
        assert!(report.is_empty(), "{what}");
        assert_same_in(&all, &c, &what, false);
    }
}

/// The dump of a database is checked and not adjusted, while that of a graph is
/// (rmp #557): a value that `INSERT` pads is refused, by a dump whose graph has
/// the type.
#[test]
fn a_database_dump_does_not_adjust_its_values() {
    let (sd, src) = crate::tx::tests::db();
    rows(
        &src,
        "CREATE GRAPH TYPE /public/t {(a:A {uid INT, s CHAR(3)})}",
    );
    rows(&src, "CREATE GRAPH /public/g ANY");
    rows(
        &src,
        "USE /public/g INSERT (:A {uid: 1, s: 'abc'}), (:A {uid: 2, s: 'a'})",
    );
    let dir = files_dir(&sd, "x");
    export::stored(&src, Stored::Database, Format::Dump, &dir, &["db"], &allow).unwrap();
    let file = Memory(std::fs::read(dir.join("db")).unwrap());
    let dump = verify(&file, "open", None, &|| Ok(())).unwrap();
    let mut c = dump.catalog.clone();
    let t = c.objects.iter().find(|o| o.name == "t").unwrap().id;
    c.objects
        .iter_mut()
        .find(|o| o.name == "g")
        .unwrap()
        .graph_type = t;
    let (d, e) = crate::tx::tests::db();
    let to = files_dir(&d, "x");
    std::fs::write(to.join("m"), with_catalog(&file.0, &c, &dump.definitions)).unwrap();
    let mut req = ImportRequest::new(Format::Dump, ImportTarget::Database, &to, "m", "r");
    req.on_invalid = OnInvalid::Skip;
    assert_eq!(import(&e, &req).unwrap().invalid, 1);
    assert_eq!(statuses(&to), ["G2000"]);
    let g = graph_at(&e, "/public/g").unwrap().0;
    let nodes = content(&e, g).nodes;
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].2[0].1, Value::string("abc"));
}

/// rmp #430: a graph of a closed type, some of whose elements lack declared
/// properties, reads back equal from each format, by each mode, into a graph
/// of its type, which then still checks its statements.
#[test]
fn a_graph_of_a_closed_type_is_imported_whole_into_its_type() {
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    rows(&e, &format!("CREATE GRAPH TYPE /public/t {TYPE}"));
    let src = graph(&e, "src", "TYPED /public/t");
    for i in 0..20 {
        let (x, s) = (["", ", x: 3"][i % 2], ["", ", s: ''", ", s: 'b'"][i % 3]);
        let w = ["", ", w: 7"][i % 5 / 4];
        run(
            &e,
            &format!(
                "USE /public/src INSERT (:A {{uid: {}{x}}})-[:K {{eid: {i}{w}}}]->(:B {{uid: {}{s}}})",
                2 * i,
                2 * i + 1
            ),
        )
        .unwrap();
    }
    let want = content(&e, src);
    for (j, format) in FORMATS.into_iter().enumerate() {
        let names = export_graph(&e, src, format, &dir, &format!("f{j}"));
        for (k, mode) in MODES.into_iter().enumerate() {
            let what = format!("{format:?} {mode:?}");
            let to = format!("to{j}{k}");
            let g = graph(&e, &to, "TYPED /public/t");
            let req = into(&to, format, &dir, &names, mode, OnInvalid::Abort);
            let s = import(&e, &req).unwrap_or_else(|err| panic!("{what}: {err}"));
            assert_eq!((s.nodes, s.edges, s.invalid), (40, 20, 0), "{what}");
            assert_same(&want, &content(&e, g), &what);
            let insert = |el: &str| run(&e, &format!("USE /public/{to} INSERT {el}"));
            assert_eq!(insert("(:C)"), Err("G2000".into()), "{what}");
            insert("(:A {x: 1})").unwrap();
        }
    }
    assert_intact(&e, "closed graphs");
}

/// A node of a JSON Lines input with input identifier `id`.
fn node_line(id: &str, label: &str, props: &str) -> String {
    format!(
        "{{\"type\":\"node\",\"id\":\"{id}\",\"labels\":[\"{label}\"],\"properties\":{{{props}}}}}\n"
    )
}

/// An edge of a JSON Lines input.
fn edge_line(label: &str, start: &str, end: &str, props: &str) -> String {
    format!(
        "{{\"type\":\"relationship\",\"label\":\"{label}\",\"start\":{{\"id\":\"{start}\"}},\
         \"end\":{{\"id\":\"{end}\"}},\"properties\":{{{props}}}}}\n"
    )
}

/// rmp #430: the names of a type that no element has used yet are compared
/// as any others; and a node that the type refuses takes no value of a
/// uniqueness constraint, so that a later node may have it.
#[test]
fn new_names_and_unique_values_of_a_closed_graph() {
    for mode in MODES {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        let g = graph(&e, "g", TYPE);
        assert!(e.token_id(TokenKind::Label, "A").is_none());
        let text = [
            node_line("1", "A", "\"uid\":1,\"x\":5,\"new\":1"),
            node_line("2", "A", "\"uid\":2,\"x\":5"),
            node_line("3", "A", "\"uid\":3,\"x\":5"),
            node_line("4", "B", "\"uid\":4"),
            node_line("5", "New", "\"uid\":5"),
            edge_line("K", "2", "4", "\"eid\":1"),
            edge_line("New", "2", "4", "\"eid\":2"),
            edge_line("K", "1", "4", "\"eid\":3"),
        ]
        .concat();
        std::fs::write(dir.join("in"), text).unwrap();
        let names = ["in".to_owned()];
        let skip = |to: &str| into(to, Format::JsonLines, &dir, &names, mode, OnInvalid::Skip);
        // Without the constraint, in a graph whose names are all new.
        let s = import(&e, &skip("g")).unwrap();
        assert_eq!((s.nodes, s.edges, s.invalid), (3, 1, 4), "{mode:?}");
        let want = sorted(&["G2000", "G2000", "G2000", "22N05"]);
        assert_eq!(statuses(&dir), want, "{mode:?}");
        let uids = |g| -> Vec<i64> { content(&e, g).nodes.iter().map(|n| n.0).collect() };
        assert_eq!(uids(g), [2, 3, 4], "{mode:?}");
        // With it: node 2 takes the value, node 3 breaks the constraint.
        let g = graph(&e, "u", TYPE);
        let a = e.token(TokenKind::Label, "A").unwrap();
        let x = e.token(TokenKind::PropertyKey, "x").unwrap();
        e.create_constraint(g, SchemaKind::Unique, Entity::Node, a, &[x])
            .unwrap();
        let s = import(&e, &skip("u")).unwrap();
        assert_eq!((s.nodes, s.edges, s.invalid), (2, 1, 5), "{mode:?}");
        let want = sorted(&["G2000", "G2000", "G2000", "22N05", "22N79"]);
        assert_eq!(statuses(&dir), want, "{mode:?}");
        assert_eq!(uids(g), [2, 4], "{mode:?}");
        assert_intact(&e, "new names");
    }
}

/// rmp #430: the node types of the endpoints are right whether the
/// identifier map of a transactional import spills or not, and with one or
/// several workers of a fast load: of the edges, those from an `A` to a `B`
/// are stored.
#[test]
fn endpoint_types_survive_a_spilled_identifier_map_and_workers() {
    const N: u64 = 6_000;
    let mut text = String::new();
    for i in 0..N {
        let label = ["A", "B"][(i % 2) as usize];
        text.push_str(&node_line(&i.to_string(), label, &format!("\"uid\":{i}")));
    }
    let ends = |j: u64| ((j * 13) % N, (j * 29 + 5 + j % 3) % N);
    for j in 0..N {
        let (s, t) = ends(j);
        let (s, t) = (s.to_string(), t.to_string());
        text.push_str(&edge_line("K", &s, &t, &format!("\"eid\":{j}")));
    }
    let want: BTreeSet<i64> = (0..N)
        .filter(|&j| ends(j).0 % 2 == 0 && ends(j).1 % 2 == 1)
        .map(|j| j as i64)
        .collect();
    assert!(!want.is_empty() && (want.len() as u64) < N);
    for (mode, quota, workers) in [
        (ImportMode::Transactional, None, 1),
        (ImportMode::Transactional, Some(160 << 10), 1),
        (ImportMode::FastLoad, None, 1),
        (ImportMode::FastLoad, None, 4),
    ] {
        let what = format!("{mode:?} {quota:?} {workers}");
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        let g = graph(&e, "g", TYPE);
        std::fs::write(dir.join("in"), &text).unwrap();
        *e.core().spill_quota_override.lock().unwrap() = quota;
        SPILLED.with(|s| s.set([false; 3]));
        let names = ["in".to_owned()];
        let mut req = into("g", Format::JsonLines, &dir, &names, mode, OnInvalid::Skip);
        req.workers = std::num::NonZeroUsize::new(workers).unwrap();
        let s = import(&e, &req).unwrap_or_else(|err| panic!("{what}: {err}"));
        assert_eq!(
            SPILLED.with(std::cell::Cell::get)[0],
            quota.is_some(),
            "{what}"
        );
        *e.core().spill_quota_override.lock().unwrap() = None;
        assert_eq!((s.nodes, s.edges), (N, want.len() as u64), "{what}");
        assert_eq!(s.invalid, N - want.len() as u64, "{what}");
        let got: BTreeSet<i64> = content(&e, g).edges.iter().map(|ed| ed.0).collect();
        assert_eq!(got, want, "{what}");
    }
}

/// A property type and a literal it accepts.
const KINDS: [(&str, &str); 3] = [("INT", "7"), ("STRING", "'s'"), ("BOOL", "true")];

/// A seeded subset of `keys`, each with an index into [`KINDS`].
fn props(ctx: &mut TestContext, keys: &[&'static str]) -> Vec<(&'static str, usize)> {
    keys.iter()
        .filter_map(|k| {
            let kind = ctx.next_in(0..KINDS.len());
            (ctx.next_in(0..3u8) > 0).then_some((*k, kind))
        })
        .collect()
}

/// `{first, <props>}` as a type declares it, or as values.
fn filler(first: String, props: &[(&str, usize)], values: bool) -> String {
    let mut parts = vec![first];
    parts.extend(props.iter().map(|(k, i)| {
        if values {
            format!("{k}: {}", KINDS[*i].1)
        } else {
            format!("{k} {}", KINDS[*i].0)
        }
    }));
    format!("{{{}}}", parts.join(", "))
}

lpg_test! {
    /// rmp #430: for seeded closed types and seeded elements, an import with
    /// skip, by each mode and from a seeded format, stores exactly the
    /// elements that `INSERT` accepts one at a time into a graph of the same
    /// type, and reports the others.
    fn an_import_accepts_exactly_what_insert_accepts(ctx) {
        const SETS: [&str; 5] = [":A", ":B", ":C", ":A&B", ""];
        const LABELS: [&str; 3] = ["E", "F", "G"];
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        let mut total = [0usize; 2];
        for round in 0..ctx.at_least(6) {
            // Two node types, `:A` always one, and up to two edge types.
            let sets = [SETS[0], SETS[ctx.next_in(1..4usize)]];
            let mut parts: Vec<String> = Vec::new();
            for s in sets {
                let ps = props(ctx, &["p", "q"]);
                parts.push(format!("({s} {})", filler("uid INT".into(), &ps, false)));
            }
            for l in &LABELS[..2] {
                let (s, t) = (*ctx.pick(&sets), *ctx.pick(&sets));
                let ps = props(ctx, &["w"]);
                parts.push(format!(
                    "({s})-[:{l} {}]->({t})",
                    filler("eid INT".into(), &ps, false)
                ));
            }
            rows(&e, &format!("CREATE GRAPH TYPE /public/t{round} {{{}}}", parts.join(", ")));
            let ty = format!("TYPED /public/t{round}");
            let src = graph(&e, &format!("src{round}"), "ANY");
            let by_insert = graph(&e, &format!("insert{round}"), &ty);
            let mut refused = 0u64;
            // The outcome of an element: both graphs get the statement, the
            // open one always stores it.
            let mut insert = |text: String| -> bool {
                run(&e, &format!("USE /public/src{round} {text}")).unwrap();
                let r = run(&e, &format!("USE /public/insert{round} {text}"));
                assert!(matches!(r.as_ref().map_err(String::as_str), Ok(()) | Err("G2000")), "{text}: {r:?}");
                refused += u64::from(r.is_err());
                total[usize::from(r.is_ok())] += 1;
                r.is_ok()
            };
            let n = ctx.at_least(12);
            let mut stored = Vec::new();
            for uid in 0..n {
                // Usually a label set of the type.
                let s = if ctx.next_in(0..4u8) > 0 { *ctx.pick(&sets) } else { *ctx.pick(&SETS) };
                let mut keys = vec!["p", "q"];
                if ctx.next_in(0..8u8) == 0 {
                    keys.push("r");
                }
                let ps = props(ctx, &keys);
                stored.push(insert(format!(
                    "INSERT ({s} {})",
                    filler(format!("uid: {uid}"), &ps, true)
                )));
            }
            let mut skipped = 0u64;
            for eid in 0..2 * n {
                let (s, t) = (ctx.next_in(0..n), ctx.next_in(0..n));
                let l = if ctx.next_in(0..8u8) > 0 { *ctx.pick(&LABELS[..2]) } else { LABELS[2] };
                let ps = props(ctx, &["w"]);
                let text = format!(
                    "MATCH (a {{uid: {s}}}), (b {{uid: {t}}}) INSERT (a)-[:{l} {}]->(b)",
                    filler(format!("eid: {eid}"), &ps, true)
                );
                if stored[s] && stored[t] {
                    insert(text);
                } else {
                    // The edge of a refused node: `INSERT` finds no endpoint.
                    run(&e, &format!("USE /public/src{round} {text}")).unwrap();
                    skipped += 1;
                }
            }
            let want = content(&e, by_insert);
            let format = *ctx.pick(&FORMATS);
            let names = export_graph(&e, src, format, &dir, &format!("f{round}"));
            for (k, mode) in MODES.into_iter().enumerate() {
                let what = format!("round {round} {format:?} {mode:?} {parts:?}");
                let to = format!("to{round}x{k}");
                let g = graph(&e, &to, &ty);
                let req = into(&to, format, &dir, &names, mode, OnInvalid::Skip);
                let s = import(&e, &req).unwrap_or_else(|err| panic!("{what}: {err}"));
                assert_same(&want, &content(&e, g), &what);
                assert_eq!(s.invalid, refused + skipped, "{what}");
                let g2000 = statuses(&dir).iter().filter(|c| *c == "G2000").count();
                assert_eq!(g2000 as u64, refused, "{what}");
            }
        }
        assert!(total.iter().all(|&n| n > 0), "refused and accepted: {total:?}");
        assert_intact(&e, "seeded types");
    }
}
