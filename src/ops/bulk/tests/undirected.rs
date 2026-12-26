//! Undirected edges in files that other programs write (rmp #580).

use super::*;
use crate::query::exec::tests::support::rows;

/// The form in which NetworkX writes an `nx.Graph` (`write_graphml` with
/// `named_key_ids=True`, which gives the key `label` the identifier that an edge
/// type needs here): `edgedefault="undirected"`, and no `directed` on an
/// edge. Each edge is undirected in both import modes, a self-loop too, and its
/// ends have no order.
#[test]
fn the_edges_of_an_undirected_networkx_graph_are_undirected() {
    for mode in [ImportMode::Transactional, ImportMode::FastLoad] {
        let (d, e) = crate::tx::tests::db();
        let dir = files_dir(&d, "x");
        std::fs::write(
            dir.join("g.graphml"),
            r#"<?xml version='1.0' encoding='utf-8'?>
<graphml xmlns="http://graphml.graphdrawing.org/xmlns" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:schemaLocation="http://graphml.graphdrawing.org/xmlns http://graphml.graphdrawing.org/xmlns/1.0/graphml.xsd">
  <key id="w" for="edge" attr.name="w" attr.type="double" />
  <key id="label" for="edge" attr.name="label" attr.type="string" />
  <key id="eid" for="edge" attr.name="eid" attr.type="long" />
  <key id="uid" for="node" attr.name="uid" attr.type="long" />
  <graph edgedefault="undirected">
    <node id="a"><data key="uid">0</data></node>
    <node id="b"><data key="uid">1</data></node>
    <node id="c"><data key="uid">2</data></node>
    <edge source="b" target="a"><data key="eid">0</data><data key="label">R</data><data key="w">0.5</data></edge>
    <edge source="b" target="c"><data key="eid">1</data><data key="label">R</data></edge>
    <edge source="c" target="c"><data key="eid">2</data><data key="label">S</data></edge>
  </graph>
</graphml>
"#,
        )
        .unwrap();
        let mut req = request(
            Format::GraphMl,
            "/public/lpg",
            &dir,
            &["g.graphml".into()],
            "r",
        );
        req.mode = mode;
        let s = import(&e, &req).unwrap();
        assert_eq!((s.nodes, s.edges, s.invalid), (3, 3, 0), "{mode:?}");
        let got: Vec<_> = (content(&e, DEFAULT_GRAPH_ID).edges.iter())
            .map(|x| (x.0, x.1, x.2, x.3.clone(), x.5))
            .collect();
        let want = [(0, 0, 1, "R"), (1, 1, 2, "R"), (2, 2, 2, "S")]
            .map(|(i, a, b, t)| (i, a, b, t.to_owned(), false));
        assert_eq!(got, want, "{mode:?}");
        assert_intact(&e, "networkx");
    }
}

/// The key `label`, whose default gives a type to every edge.
const TYPE_R: &str =
    r#"<key id="label" for="edge" attr.name="label" attr.type="string"><default>R</default></key>"#;

/// Files that NetworkX wrote (`networkx/README.md`), a graph and a multigraph
/// by each of its two writers. Its edges have no type, so lpg refuses the files
/// as they are and stores nothing. With a type every edge is undirected and
/// every value is that of the script, also where two edges have one `id`,
/// which NetworkX writes for a multigraph.
#[test]
fn files_of_networkx_need_only_an_edge_type() {
    let str = |s: &str| Value::String(s.into());
    let (ana, bo, zoe) = (str("Ana"), str("Bo"), str("Zoë & <Co>"));
    let (int, float, null) = (Value::Int, Value::Float, Value::Null);
    // Each edge but the self-loop is matched from both ends.
    let graph = [
        (
            "MATCH (n) RETURN n.name AS a, n.age AS b ORDER BY a",
            vec![
                vec![ana.clone(), int(30)],
                vec![bo.clone(), int(41)],
                vec![zoe.clone(), int(7)],
                vec![null.clone(), null.clone()],
            ],
        ),
        (
            "MATCH (a)~[e:R]~(b) \
             RETURN a.name AS a, b.name AS b, e.weight AS w, e.since AS s ORDER BY a, b",
            vec![
                vec![ana.clone(), bo.clone(), float(1.5), int(2001)],
                vec![bo.clone(), ana, float(1.5), int(2001)],
                vec![bo.clone(), zoe.clone(), float(2.0), int(1999)],
                vec![zoe.clone(), bo, float(2.0), int(1999)],
                vec![zoe.clone(), zoe, float(0.25), null],
            ],
        ),
    ];
    let multigraph = [
        ("MATCH (n) RETURN COUNT(*) AS n", vec![vec![int(2)]]),
        (
            "MATCH (a)~[e:R]~(b) RETURN e.w AS w, COUNT(*) AS n, COUNT(DISTINCT a) AS a ORDER BY w",
            vec![
                vec![int(1), int(2), int(2)],
                vec![int(2), int(2), int(2)],
                vec![int(3), int(1), int(1)],
            ],
        ),
    ];
    for (text, nodes, want) in [
        (
            include_str!("networkx/etree/networkx-undirected.graphml"),
            4,
            &graph,
        ),
        (
            include_str!("networkx/lxml/networkx-undirected.graphml"),
            4,
            &graph,
        ),
        (
            include_str!("networkx/etree/networkx-undirected-multi.graphml"),
            2,
            &multigraph,
        ),
        (
            include_str!("networkx/lxml/networkx-undirected-multi.graphml"),
            2,
            &multigraph,
        ),
    ] {
        assert_eq!(text.matches("<graph ").count(), 1);
        let typed = text.replace("<graph ", &format!("{TYPE_R}<graph "));
        for mode in [ImportMode::Transactional, ImportMode::FastLoad] {
            let (d, e) = crate::tx::tests::db();
            let dir = files_dir(&d, "x");
            std::fs::write(dir.join("as-written.graphml"), text).unwrap();
            std::fs::write(dir.join("typed.graphml"), &typed).unwrap();
            let import = |name: &str, report: &str| {
                let names = [format!("{name}.graphml")];
                let mut req = request(Format::GraphMl, "/public/lpg", &dir, &names, report);
                req.mode = mode;
                import(&e, &req)
            };
            let refused = import("as-written", "r0").unwrap_err();
            assert_eq!(refused.code(), "22N05", "{mode:?}: {refused}");
            assert_eq!(
                report_lines(&dir, "r0")[0]["reason"],
                "input failed validation: an edge without a type"
            );
            let all = "MATCH (n) RETURN COUNT(*) AS n";
            assert_eq!(rows(&e, all), [[int(0)]], "{mode:?}");
            let s = import("typed", "r1").unwrap();
            assert_eq!((s.nodes, s.edges, s.invalid), (nodes, 3, 0), "{mode:?}");
            for (query, want) in want {
                assert_eq!(&rows(&e, query), want, "{mode:?}: {query}");
            }
            let directed = "MATCH ()-[e]->() RETURN COUNT(*) AS n";
            assert_eq!(rows(&e, directed), [[int(0)]], "{mode:?}");
            assert_intact(&e, "networkx");
        }
    }
}
