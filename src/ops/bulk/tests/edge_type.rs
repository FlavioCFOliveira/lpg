//! The edge type that a request gives to the edges of a file
//! ([`InputFile::edge_type`]; rmp #580).

use super::super::import::graph_at;
use super::*;
use crate::query::exec::tests::support::rows;

const MODES: [ImportMode; 2] = [ImportMode::Transactional, ImportMode::FastLoad];

/// The formats that can leave the type of an edge out. Each file of
/// [`input`] holds the nodes 0 (`A`), 1 and 2 (`B`), and the edges 0 and 2
/// without a type and 1 of type `S`, all from node 0.
const FORMATS: [Format; 3] = [Format::Csv, Format::JsonLines, Format::GraphMl];

/// Writes the file of `format` into `dir`; its names.
fn input(format: Format, dir: &Path) -> Vec<String> {
    let files: &[(&str, &str)] = match format {
        Format::Csv => &[
            ("n.csv", ":ID,:LABEL,uid:long\na,A,0\nb,B,1\nc,B,2\n"),
            (
                "e.csv",
                ":START_ID,:END_ID,:TYPE,eid:long\na,b,,0\na,c,S,1\na,c,,2\n",
            ),
        ],
        Format::JsonLines => &[(
            "g.jsonl",
            r#"{"type":"node","id":"a","labels":["A"],"properties":{"uid":0}}
{"type":"node","id":"b","labels":["B"],"properties":{"uid":1}}
{"type":"node","id":"c","labels":["B"],"properties":{"uid":2}}
{"type":"relationship","id":"0","properties":{"eid":0},"start":{"id":"a"},"end":{"id":"b"}}
{"type":"relationship","id":"1","label":"S","properties":{"eid":1},"start":{"id":"a"},"end":{"id":"c"}}
{"type":"relationship","id":"2","properties":{"eid":2},"start":{"id":"a"},"end":{"id":"c"}}
"#,
        )],
        _ => &[(
            "g.graphml",
            r#"<graphml xmlns="http://graphml.graphdrawing.org/xmlns">
  <key id="labels" for="node" attr.name="labels" attr.type="string"/>
  <key id="uid" for="node" attr.name="uid" attr.type="long"/>
  <key id="label" for="edge" attr.name="label" attr.type="string"/>
  <key id="eid" for="edge" attr.name="eid" attr.type="long"/>
  <graph edgedefault="directed">
    <node id="a"><data key="labels">:A</data><data key="uid">0</data></node>
    <node id="b"><data key="labels">:B</data><data key="uid">1</data></node>
    <node id="c"><data key="labels">:B</data><data key="uid">2</data></node>
    <edge source="a" target="b"><data key="eid">0</data></edge>
    <edge source="a" target="c"><data key="label">S</data><data key="eid">1</data></edge>
    <edge source="a" target="c"><data key="eid">2</data></edge>
  </graph>
</graphml>
"#,
        )],
    };
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    files.iter().map(|(name, _)| (*name).to_owned()).collect()
}

/// The request importing `names` into `path`, whose edges without a type
/// take `ty`.
fn typed(
    format: Format,
    path: &str,
    dir: &Path,
    names: &[String],
    report: &str,
    ty: Option<&str>,
) -> ImportRequest {
    let mut req = request(format, path, dir, names, report);
    let file = req.edges.first_mut().unwrap_or(&mut req.nodes[0]);
    file.edge_type = ty.map(str::to_owned);
    req
}

/// The number, type and direction of each edge of `graph`.
fn edges(e: &Engine, graph: u64) -> Vec<(i64, String, bool)> {
    let edges = content(e, graph).edges;
    edges.into_iter().map(|x| (x.0, x.3, x.5)).collect()
}

/// `(number, type)` of directed edges, as [`edges`] gives them.
fn want(edges: &[(i64, &str)]) -> Vec<(i64, String, bool)> {
    (edges.iter().map(|(i, t)| (*i, (*t).to_owned(), true))).collect()
}

/// An edge without a type takes that of the request, and one that names its
/// type keeps it. Without the setting, or with a name that no edge type can
/// have, the first such edge is an invalid record: the import stores nothing,
/// or with [`OnInvalid::Skip`] the other edge.
#[test]
fn an_edge_without_a_type_takes_that_of_its_file() {
    let long = "x".repeat(crate::catalog::MAX_NAME + 1);
    let no_type = "input failed validation: an edge without a type; \
                   `edge_type` of its `InputFile` gives one";
    for format in FORMATS {
        for mode in MODES {
            for (ty, refused) in [
                (Some("R"), None),
                (None, Some(("22N05", no_type))),
                (Some(""), Some(("22N11", "is empty or holds U+0000"))),
                (Some("a\0b"), Some(("22N11", "is empty or holds U+0000"))),
                (Some(&*long), Some(("22N11", "longer than 65 532 bytes"))),
            ] {
                let what = format!(
                    "{format:?} {mode:?} {:?}",
                    ty.map(|t| t.get(..8).unwrap_or(t))
                );
                let (d, e) = crate::tx::tests::db();
                let dir = files_dir(&d, "x");
                let names = input(format, &dir);
                let mut req = typed(format, "/public/lpg", &dir, &names, "r0", ty);
                req.mode = mode;
                let Some((code, why)) = refused else {
                    let s = import(&e, &req).unwrap_or_else(|err| panic!("{what}: {err}"));
                    assert_eq!((s.nodes, s.edges, s.invalid), (3, 3, 0), "{what}");
                    let all = want(&[(0, "R"), (1, "S"), (2, "R")]);
                    assert_eq!(edges(&e, DEFAULT_GRAPH_ID), all, "{what}");
                    assert_intact(&e, &what);
                    continue;
                };
                let err = import(&e, &req).unwrap_err();
                assert_eq!(err.code(), code, "{what}: {err}");
                assert!(content(&e, DEFAULT_GRAPH_ID).nodes.is_empty(), "{what}");
                req.on_invalid = OnInvalid::Skip;
                req.report = "r1".into();
                let s = import(&e, &req).unwrap_or_else(|err| panic!("{what}: {err}"));
                assert_eq!((s.nodes, s.edges, s.invalid), (3, 1, 2), "{what}");
                for (report, lines) in [("r0", 1), ("r1", 2)] {
                    let got = report_lines(&dir, report);
                    assert_eq!(got.len(), lines, "{what}: {got:?}");
                    for l in got {
                        assert_eq!(l["gqlstatus"], code, "{what}: {l}");
                        assert!(l["reason"].as_str().unwrap().contains(why), "{what}: {l}");
                    }
                }
                assert_eq!(edges(&e, DEFAULT_GRAPH_ID), want(&[(1, "S")]), "{what}");
                assert_intact(&e, &what);
            }
        }
    }
}

/// The type of the request is checked against a closed graph's type as a type
/// of the file is.
#[test]
fn a_closed_graph_checks_the_type_of_the_file() {
    let (d, e) = crate::tx::tests::db();
    let dir = files_dir(&d, "x");
    for (i, format) in FORMATS.into_iter().enumerate() {
        let names = input(format, &dir);
        for (j, mode) in MODES.into_iter().enumerate() {
            for (ty, kept) in [
                ("R", &[(0, "R"), (1, "S"), (2, "R")][..]),
                ("T", &[(1, "S")][..]),
            ] {
                let what = format!("{format:?} {mode:?} {ty}");
                let name = format!("/public/g{i}{j}{ty}");
                rows(
                    &e,
                    &format!(
                        "CREATE GRAPH {name} {{(a:A {{uid INT}}), (b:B {{uid INT}}), \
                         (a)-[:R {{eid INT}}]->(b), (a)-[:S {{eid INT}}]->(b)}}"
                    ),
                );
                let report = format!("r{i}{j}{ty}");
                let mut req = typed(format, &name, &dir, &names, &report, Some(ty));
                req.mode = mode;
                req.on_invalid = OnInvalid::Skip;
                let s = import(&e, &req).unwrap_or_else(|err| panic!("{what}: {err}"));
                let bad = 3 - kept.len() as u64;
                assert_eq!((s.nodes, s.edges, s.invalid), (3, 3 - bad, bad), "{what}");
                for l in report_lines(&dir, &report) {
                    assert_eq!(l["gqlstatus"], "G2000", "{what}: {l}");
                }
                let graph = graph_at(&e, &name).unwrap().0;
                assert_eq!(edges(&e, graph), want(kept), "{what}");
            }
        }
    }
    assert_intact(&e, "closed graphs");
}

/// What a GraphML edge says of its type stands before the request: its data,
/// also when empty, the default of the key `label`, and the attribute
/// `label`, which may not say another type. An undirected edge stays so.
#[test]
fn a_graphml_edge_that_says_its_type_keeps_it() {
    let default = "<default>D</default>";
    for (key, edge, got) in [
        ("", "", Ok("R")),
        (default, "", Ok("D")),
        (default, r#"><data key="label">S</data"#, Ok("S")),
        ("", r#"><data key="label"></data"#, Err("22N11")),
        ("", r#" label="R""#, Ok("R")),
        ("", r#" label="S""#, Err("22N05")),
    ] {
        for mode in MODES {
            let what = format!("{mode:?} {key} {edge}");
            let (d, e) = crate::tx::tests::db();
            let dir = files_dir(&d, "x");
            let text = format!(
                r#"<graphml><key id="label" for="edge" attr.name="label" attr.type="string">{key}</key>
<graph edgedefault="undirected"><node id="a"/><edge source="a" target="a"{edge}></edge></graph></graphml>"#
            );
            std::fs::write(dir.join("g"), text).unwrap();
            let names = ["g".to_owned()];
            let mut req = typed(Format::GraphMl, "/public/lpg", &dir, &names, "r", Some("R"));
            req.mode = mode;
            let r = import(&e, &req);
            match got {
                Ok(ty) => {
                    r.unwrap_or_else(|err| panic!("{what}: {err}"));
                    let n = rows(&e, &format!("MATCH ()~[e:{ty}]~() RETURN COUNT(*) AS n"));
                    assert_eq!(n, [[Value::Int(1)]], "{what}");
                }
                Err(code) => assert_eq!(r.unwrap_err().code(), code, "{what}"),
            }
        }
    }
}

/// A JSON Lines `label` that is not a string is an invalid record, with the
/// setting too: the line names a type that cannot be read.
#[test]
fn a_json_lines_label_that_is_no_string_is_refused() {
    for label in ["null", "1", "[\"S\"]"] {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        let text = format!(
            "{{\"type\":\"node\",\"id\":\"a\"}}\n{{\"type\":\"relationship\",\"label\":{label},\
             \"start\":{{\"id\":\"a\"}},\"end\":{{\"id\":\"a\"}}}}\n"
        );
        std::fs::write(dir.join("g"), text).unwrap();
        let names = ["g".to_owned()];
        let req = typed(
            Format::JsonLines,
            "/public/lpg",
            &dir,
            &names,
            "r",
            Some("R"),
        );
        assert_eq!(import(&e, &req).unwrap_err().code(), "22N05", "{label}");
        assert_eq!(
            report_lines(&dir, "r")[0]["reason"],
            "input failed validation: an edge whose label is not a string"
        );
    }
}
