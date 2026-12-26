//! Every form of closed graph type through a native dump (rmp #604): what a
//! database holds can be imported, and a type that breaks a rule is refused.

use std::collections::BTreeSet;

use super::super::dump::{Memory, verify};
use super::robust::with_catalog;
use super::*;
use crate::catalog::{Definition, INLINE_TYPE, Kind, MAX_NAME};
use crate::ops::bulk::import::graph_at;
use crate::query::exec::Params;
use crate::query::exec::tests::support::{rows, rows_in};
use crate::query::graph_type::{EdgeType, GraphType, MAX_KEY_LABELS, NodeType};
use crate::tx::tests::{db, reopen};

/// For each feature, a graph type that needs it and elements of the type.
pub(crate) const TYPES: [(&str, &str, &str); 10] = [
    (
        "GG20",
        "NODE TYPE P (:A {uid INT}), NODE TYPE Q (:B {uid INT}), \
         DIRECTED EDGE TYPE R (P)-[:K {eid INT}]->(Q)",
        "(:A {uid: 1})-[:K {eid: 1}]->(:B {uid: 2})",
    ),
    (
        "GG21",
        "(a:A => :X&Y {uid INT}), (a)-[:K => :L {eid INT}]->(a)",
        "(:A&X {uid: 1})-[:K {eid: 1}]->(:A {uid: 2}), (:A&X&Y {uid: 3})",
    ),
    (
        "GG22",
        "NODE TYPE N ({uid INT}), (:A&B {uid INT})",
        "(:N {uid: 1}), (:A&B {uid: 2})",
    ),
    ("GG23", "({uid INT})", "({uid: 1}), ({uid: 2})"),
    (
        "GG23 beside other types",
        "(n {uid INT}), (:A {uid INT})",
        "({uid: 1}), (:A {uid: 2})",
    ),
    (
        "GG24",
        "(:A {uid INT, x INT}), (:A {uid INT, y STRING}), (:A&B {uid INT}), \
         (:A => :B {uid INT, z BOOL})",
        "(:A {uid: 1, x: 1}), (:A {uid: 2, y: 'y'}), (:A&B {uid: 3}), (:A&B {uid: 4, z: TRUE})",
    ),
    (
        "GG25, ends",
        "(a:A {uid INT}), (b:B {uid INT}), (a)-[:K {eid INT}]->(b), (b)-[:K {eid INT}]->(a)",
        "(a:A {uid: 1})-[:K {eid: 1}]->(b:B {uid: 2}), (b)-[:K {eid: 2}]->(a)",
    ),
    (
        "GG25, properties",
        "(a:A {uid INT}), (a)-[:K {eid INT, x INT}]->(a), (a)-[:K {eid INT, y INT}]->(a)",
        "(a:A {uid: 1})-[:K {eid: 1, x: 1}]->(b:A {uid: 2}), (b)-[:K {eid: 2, y: 2}]->(a)",
    ),
    (
        "GG26",
        "(a:A {uid INT, x INT}), (b:B {uid INT, x STRING}), (a)-[:K {eid INT, x BOOL}]->(b)",
        "(:A {uid: 1, x: 1})-[:K {eid: 1, x: TRUE}]->(:B {uid: 2, x: 'x'})",
    ),
    (
        "GH02",
        "(a:A {uid INT}), (b:B {uid INT}), (a)~[:K {eid INT}]~(b), (a)-[:K {eid INT}]->(b), \
         (a)~[:K {eid INT}]~(a)",
        "(a:A {uid: 1})~[:K {eid: 1}]~(b:B {uid: 2}), (a)-[:K {eid: 2}]->(b), (a)~[:K {eid: 3}]~(a)",
    ),
];

/// The names and definitions of the graph types of `e`.
fn types(e: &Engine) -> BTreeSet<(String, Vec<u8>)> {
    e.core()
        .catalog
        .objects()
        .values()
        .filter_map(|o| match &o.definition {
            Definition::GraphType(b) => Some((o.name.clone(), b.clone())),
            _ => None,
        })
        .collect()
}

/// The whole of `from` in a new database, by a native dump.
fn moved(from: &Engine, files: &Path) -> (tempfile::TempDir, Engine) {
    let _ = std::fs::remove_file(files.join("db"));
    let _ = std::fs::remove_file(files.join("r"));
    export::stored(from, Stored::Database, Format::Dump, files, &["db"], &allow).unwrap();
    let (d, e) = db();
    let req = ImportRequest::new(Format::Dump, ImportTarget::Database, files, "db", "r");
    let s = import(&e, &req).unwrap_or_else(|err| panic!("{}: {err}", err.code()));
    assert_eq!(s.invalid, 0);
    (d, e)
}

/// A database with a graph type of each form, each used by name and inline by
/// a graph with elements, leaves in a dump and is imported whole: the types,
/// the graphs, and what they refuse.
#[test]
fn every_form_of_graph_type_leaves_and_enters_in_a_dump() {
    let (d, e) = db();
    for (i, (what, ty, data)) in TYPES.iter().enumerate() {
        rows(&e, &format!("CREATE GRAPH TYPE /public/t{i} {{{ty}}}"));
        rows(&e, &format!("CREATE GRAPH /public/g{i} TYPED /public/t{i}"));
        rows(&e, &format!("CREATE GRAPH /public/h{i} {{{ty}}}"));
        for g in ["g", "h"] {
            rows(&e, &format!("USE /public/{g}{i} INSERT {data}"));
        }
        assert_intact(&e, what);
    }
    let files = files_dir(&d, "x");
    let (_d, new) = moved(&e, &files);
    assert_intact(&new, "imported");
    assert_eq!(types(&new), types(&e));
    let of = |e: &Engine, g: &str| content(e, graph_at(e, g).unwrap().0);
    for (i, (what, _, data)) in TYPES.iter().enumerate() {
        for g in ["g", "h"] {
            let path = format!("/public/{g}{i}");
            let (a, b) = (of(&e, &path), of(&new, &path));
            assert!(!a.nodes.is_empty(), "{what}");
            assert_same_in(&a, &b, what, false);
            rows(&new, &format!("USE {path} INSERT {data}"));
            for e in [&e, &new] {
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                let text = format!("USE {path} INSERT (:Other {{uid: 9}})");
                let r = rows_in(&mut tx, &text, &Params::new());
                assert_eq!(r.expect_err(what).code(), "G2000", "{what}");
                tx.abort();
            }
        }
    }
    assert_intact(&new, "written after the import");
}

/// A dump whose graph type breaks a rule that a statement would refuse is
/// refused with 22N05, and the same type without the breach is taken.
#[test]
fn a_dump_with_a_graph_type_that_breaks_a_rule_is_refused() {
    let set = |ls: &[&str]| ls.iter().map(|l| (*l).to_owned()).collect::<BTreeSet<_>>();
    let node = |name: Option<&str>, key: &[&str], labels: &[&str]| NodeType {
        name: name.map(str::to_owned),
        key: set(key),
        labels: set(labels),
        props: Vec::new(),
    };
    let edge = |name: Option<&str>, directed, src, dst| EdgeType {
        name: name.map(str::to_owned),
        label: "K".to_owned(),
        implied: BTreeSet::new(),
        directed,
        src,
        dst,
        props: Vec::new(),
    };
    let (a, b) = (node(None, &["A"], &["A"]), node(None, &["B"], &["B"]));
    let many: Vec<String> = (0..=MAX_KEY_LABELS).map(|i| format!("l{i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let with = |nodes: Vec<NodeType>, edges: Vec<EdgeType>| GraphType { nodes, edges };
    let two = || vec![a.clone(), b.clone()];
    let implied = |l: &str| EdgeType {
        implied: set(&[l]),
        ..edge(None, true, 0, 1)
    };
    let cases = [
        (
            "two equal node types",
            with(vec![a.clone(), node(Some("N"), &["A"], &["A"])], vec![]),
            with(
                vec![a.clone(), node(Some("N"), &["A"], &["A", "B"])],
                vec![],
            ),
        ),
        (
            "two node types without labels",
            with(vec![node(None, &[], &[]), node(None, &[], &[])], vec![]),
            with(vec![node(None, &[], &[]), a.clone()], vec![]),
        ),
        (
            "two equal edge types",
            with(
                two(),
                vec![edge(None, true, 0, 1), edge(Some("E"), true, 0, 1)],
            ),
            with(
                two(),
                vec![edge(None, true, 0, 1), edge(Some("E"), true, 1, 0)],
            ),
        ),
        (
            "two equal undirected edge types",
            with(
                two(),
                vec![edge(None, false, 0, 1), edge(None, false, 1, 0)],
            ),
            with(two(), vec![edge(None, false, 0, 1), edge(None, true, 1, 0)]),
        ),
        (
            "one name for a node type and an edge type",
            with(
                vec![node(Some("N"), &["A"], &["A"]), b.clone()],
                vec![edge(Some("N"), true, 0, 1)],
            ),
            with(
                vec![node(Some("N"), &["A"], &["A"]), b.clone()],
                vec![edge(Some("E"), true, 0, 1)],
            ),
        ),
        (
            "too many key labels",
            with(vec![node(None, &many, &many)], vec![]),
            with(vec![node(None, &many[1..], &many)], vec![]),
        ),
        (
            "labels without a key",
            with(vec![node(None, &[], &["A"])], vec![]),
            with(vec![node(None, &["A"], &["A", "B"])], vec![]),
        ),
        (
            "an edge type that implies its label",
            with(two(), vec![implied("K")]),
            with(two(), vec![implied("L")]),
        ),
    ];
    let (d, e) = db();
    rows(&e, "CREATE GRAPH TYPE /public/gt {(:A)}");
    let files = files_dir(&d, "x");
    export::stored(&e, Stored::Database, Format::Dump, &files, &["db"], &allow).unwrap();
    let good = std::fs::read(files.join("db")).unwrap();
    let file = Memory(good.clone());
    let dump = verify(&file, "db", None, &|| Ok(())).unwrap();
    for (what, bad, valid) in cases {
        for (g, want) in [(bad, Err("22N05")), (valid, Ok(()))] {
            let mut c = dump.catalog.clone();
            let t = c.objects.iter_mut().find(|o| o.name == "gt").unwrap();
            t.definition = g.encode();
            std::fs::write(files.join("m"), with_catalog(&good, &c, &dump.definitions)).unwrap();
            let _ = std::fs::remove_file(files.join("r"));
            let (_d, new) = db();
            let req = ImportRequest::new(Format::Dump, ImportTarget::Database, &files, "m", "r");
            let got = import(&new, &req).map(|_| ());
            assert_eq!(got.as_ref().map_err(Error::code).copied(), want, "{what}");
        }
    }
}

/// A graph with the longest name, 16 383 characters of 4 bytes, has an inline
/// type, whose object has a longer name: it is made, copied over itself, read
/// after an open, exported, imported and dropped. No other object may have a
/// longer name.
#[test]
fn a_graph_with_the_longest_name_has_an_inline_type() {
    let (d, e) = db();
    let name = "\u{10400}".repeat(MAX_NAME / 4);
    assert_eq!(name.len(), MAX_NAME);
    let g = format!("/public/`{name}`");
    rows(&e, &format!("CREATE GRAPH {g} {{(:A {{uid INT}})}}"));
    rows(&e, &format!("USE {g} INSERT (:A {{uid: 1}})"));
    rows(
        &e,
        &format!("CREATE OR REPLACE GRAPH {g} LIKE {g} AS COPY OF {g}"),
    );
    drop(e);
    let e = reopen(d.path());
    let files = files_dir(&d, "x");
    let (_d, new) = moved(&e, &files);
    for e in [&e, &new] {
        let inline = format!("{INLINE_TYPE}{name}");
        assert_eq!(types(e).first().map(|t| &t.0), Some(&inline));
        let q = format!("USE {g} MATCH (a:A) RETURN a.uid AS u");
        assert_eq!(rows(e, &q), [[Value::Int(1)]]);
        assert_intact(e, "a long name");
        rows(e, &format!("DROP GRAPH {g}"));
        assert!(types(e).is_empty());
        assert_intact(e, "the graph dropped");
    }
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let long = format!("{INLINE_TYPE}{name}");
    let none = GraphType::default().encode();
    for (kind, name, ok) in [
        (Kind::Schema, long.clone(), false),
        (Kind::Graph, long.clone(), false),
        (Kind::GraphType, format!("{long}a"), false),
        (Kind::GraphType, format!("{name}a"), false),
        (Kind::GraphType, long, true),
    ] {
        let r = match kind {
            Kind::Schema => tx.create_schema(crate::catalog::ROOT, &name, OWNER),
            Kind::Graph => tx.create_graph(DEFAULT_SCHEMA_ID, &name, OWNER, None),
            _ => tx.create_graph_type(DEFAULT_SCHEMA_ID, &name, OWNER, &none),
        };
        assert_eq!(r.is_ok(), ok, "{kind:?} of {} bytes", name.len());
    }
    tx.abort();
}
