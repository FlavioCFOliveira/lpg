# GraphML files written by NetworkX

NetworkX 3.7 wrote these files on 2026-12-26 with `write_graphml`. They are unchanged. The graphs are the project's own data: an undirected graph with attributes and a self-loop, and an undirected multigraph with parallel edges and a self-loop. Test: `files_of_networkx_import_with_an_edge_type` in `../undirected.rs`.

| Directory | Installation | Writer that `write_graphml` uses |
|---|---|---|
| `etree/` | NetworkX alone | `write_graphml_xml`, with Python's `xml.etree` |
| `lxml/` | NetworkX with its extras, lxml 6.2.1 | `write_graphml_lxml` |

In the multigraph files the edge between `a` and `b` and the self-loop of `b` both have the `id` `0`: NetworkX writes the key of an edge, which is unique only between two nodes. The GraphML 1.0 schema makes the `id` of an edge unique (`edge_id_unique` in `graphml-structure.xsd`).

The script, run as `python3 -I write.py <directory of the packages> <output directory>`:

```python
import sys
sys.path.insert(0, sys.argv[1])
import networkx as nx
g = nx.Graph()
g.add_node("a", name="Ana", age=30)
g.add_node("b", name="Bo", age=41)
g.add_node("c", name="Zoë & <Co>", age=7)
g.add_node("d")
g.add_edge("a", "b", weight=1.5, since=2001)
g.add_edge("c", "b", weight=2.0, since=1999)
g.add_edge("c", "c", weight=0.25)
nx.write_graphml(g, sys.argv[2] + "/networkx-undirected.graphml")
m = nx.MultiGraph()
m.add_edge("a", "b", w=1)
m.add_edge("b", "a", w=2)
m.add_edge("b", "b", w=3)
nx.write_graphml(m, sys.argv[2] + "/networkx-undirected-multi.graphml")
print(nx.__version__)
```
