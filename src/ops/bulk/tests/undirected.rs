//! Undirected edges in files that other programs write (rmp #580).

use super::*;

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
