//! Tests of the dataset harness (rmp #108): the catalogue and the cache,
//! the parallel preparation and its cache, the node partitions and the
//! edge statements, the equivalence of the bulk and parallel paths on
//! generated datasets, the retry of an edge batch, and one dataset test
//! per catalogue dataset (group `datasets`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::catalogue::{Catalogue, Checksum, Tier, cached_files, check_cache_location};
use super::ingest::{
    EdgeReader, EdgeRow, GraphDigest, NodeKey, ParallelOptions, batch_statements, node_keys,
    retry_delay,
};
use super::prepare::{
    CsvSet, Dedup, Prepared, Rows, SortLimits, Source, Table, TableKind, id_space, merge,
    prepare_with,
};
use super::{Converter, check_equivalence, prepare};
use crate::Parameters;
use crate::ops::bulk::IdType;
use crate::test_support::env::{MAX_INGEST_SESSIONS, RandomEnv, Suppress};
use crate::test_support::generator::{EDGE_TYPES_NAMED, GenEdge, GenNode, property_graph};
use crate::test_support::lpg_test;
use crate::test_support::random::{Datasets, murmur3};
use crate::types::Value;
use crate::types::lexical::{NoContents, annotated};

// ---------------------------------------------------------------------
// A generated dataset: raw JSON Lines sources and their converter.
// ---------------------------------------------------------------------

/// The ID space of the generated nodes.
const SPACE: &str = "G";

/// The label the first node table gives by its file (Neo4j's
/// `--nodes=Label=file`); the other labels are in the label field.
const FILE_LABEL: &str = "A";

/// The label column of a table whose labels may hold `;` (TS-26).
const LABEL_COLUMN: &str = ":LABEL:lpg:LIST<STRING>";

/// The converter of the generated sources: one JSON object per line, a
/// node `{"uid": n, "labels": [...], "props": {name: annotated}}` or an
/// edge `{"src": uid, "dst": uid, "type": t, "props": {...}}`. Nodes with
/// label [`FILE_LABEL`] go to table `nodes-a`, which gives that label by
/// its file, the others to `nodes`; both keyed by `uid` (an INT64 ID,
/// stored as property `uid`), with their other labels in a [`LABEL_COLUMN`]
/// and each property in an `lpg:annotated` column. Edges go to one table
/// per type, without a key. Few tables keep the open handles of a test
/// under the framework's limit (`HANDLE_LIMIT`).
struct GenConverter {
    node_cols: Vec<String>,
    edge_cols: Vec<String>,
}

impl Converter for GenConverter {
    fn id(&self) -> String {
        let cols = format!("{:?}{:?}", self.node_cols, self.edge_cols);
        format!("generated-v2-{:X}", murmur3(cols.as_bytes()))
    }

    fn tables(&self) -> Vec<Table> {
        let annotated = |cols: &[String]| -> Vec<String> {
            cols.iter().map(|c| format!("{c}:lpg:annotated")).collect()
        };
        let mut header = vec![format!("uid:ID({SPACE})"), LABEL_COLUMN.to_owned()];
        header.extend(annotated(&self.node_cols));
        let mut out = vec![
            Table {
                name: "nodes-a".to_owned(),
                kind: TableKind::Nodes {
                    labels: vec![FILE_LABEL.to_owned()],
                },
                header: header.clone(),
                dedup: Dedup::Key(1),
            },
            Table {
                name: "nodes".to_owned(),
                kind: TableKind::Nodes { labels: Vec::new() },
                header,
                dedup: Dedup::Key(1),
            },
        ];
        for (i, ty) in EDGE_TYPES_NAMED.iter().enumerate() {
            let mut header = vec![format!(":START_ID({SPACE})"), format!(":END_ID({SPACE})")];
            header.extend(annotated(&self.edge_cols));
            out.push(Table {
                name: format!("e{i}"),
                kind: TableKind::Edges {
                    ty: (*ty).to_owned(),
                },
                header,
                dedup: Dedup::None,
            });
        }
        out
    }

    fn id_type(&self) -> IdType {
        IdType::Integer
    }

    fn convert(&self, source: &Path, out: &mut Rows) -> Result<(), String> {
        let text = std::fs::read_to_string(source).map_err(|e| e.to_string())?;
        let fields = |props: &serde_json::Value, cols: &[String]| -> Vec<String> {
            cols.iter()
                .map(|c| {
                    props
                        .get(c)
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned()
                })
                .collect()
        };
        for (n, line) in text.lines().enumerate() {
            let v: serde_json::Value =
                serde_json::from_str(line).map_err(|e| format!("line {}: {e}", n + 1))?;
            let props = &v["props"];
            if let Some(uid) = v.get("uid").and_then(serde_json::Value::as_i64) {
                let labels: Vec<&str> = v["labels"]
                    .as_array()
                    .ok_or("labels")?
                    .iter()
                    .filter_map(|l| l.as_str())
                    .collect();
                let by_file = labels.contains(&FILE_LABEL);
                let rest: Vec<String> = labels
                    .into_iter()
                    .filter(|l| *l != FILE_LABEL)
                    .map(str::to_owned)
                    .collect();
                let rest = crate::ops::bulk::export::labels_lexical(&rest);
                let mut row = vec![uid.to_string(), rest];
                row.extend(fields(props, &self.node_cols));
                out.push(usize::from(!by_file), row);
            } else {
                let ty = v["type"].as_str().ok_or("type")?;
                let t = EDGE_TYPES_NAMED
                    .iter()
                    .position(|x| *x == ty)
                    .ok_or("unknown type")?;
                let mut row = vec![v["src"].to_string(), v["dst"].to_string()];
                row.extend(fields(props, &self.edge_cols));
                out.push(2 + t, row);
            }
        }
        Ok(())
    }
}

/// A generated graph: 1 to 5 independent property graphs side by side
/// (`test_support::generator::property_graph`: every property kind, labels and
/// types holding `:`, `;` and `\`, self-loops and parallel edges), with
/// `uid` and `eid` renumbered over the whole graph.
fn generate(rng: &mut ChaCha8Rng) -> (Vec<GenNode>, Vec<GenEdge>) {
    let (mut nodes, mut edges) = (Vec::new(), Vec::new());
    for _ in 0..rng.random_range(1..=5) {
        let n = rng.random_range(4..=24);
        let m = rng.random_range(0..=36);
        let (ns, es) = property_graph(rng.random(), n, m, rng.random_bool(0.5));
        let offset = nodes.len();
        for mut node in ns {
            set(&mut node.props, "uid", nodes.len());
            nodes.push(node);
        }
        for mut e in es {
            set(&mut e.props, "eid", edges.len());
            // The datasets hold directed edges only.
            e.directed = true;
            e.src += offset;
            e.dst += offset;
            edges.push(e);
        }
    }
    (nodes, edges)
}

/// A generated graph with one weakly connected component: a property
/// graph of 9 to 40 nodes whose every node after the first gets an edge
/// from an earlier node, drawn at random (a random spanning tree), so
/// that the parallel path's edge sessions all work on one component.
fn generate_giant(rng: &mut ChaCha8Rng) -> (Vec<GenNode>, Vec<GenEdge>) {
    let n = rng.random_range(9..=40);
    let m = rng.random_range(0..=36);
    let (mut nodes, mut edges) = property_graph(rng.random(), n, m, rng.random_bool(0.5));
    for i in 1..n {
        edges.push(GenEdge {
            directed: true,
            src: rng.random_range(0..i),
            dst: i,
            ty: EDGE_TYPES_NAMED[rng.random_range(0..EDGE_TYPES_NAMED.len())].to_owned(),
            props: vec![("eid".to_owned(), Value::Int(0))],
        });
    }
    for (i, node) in nodes.iter_mut().enumerate() {
        set(&mut node.props, "uid", i);
    }
    for (i, e) in edges.iter_mut().enumerate() {
        e.directed = true;
        set(&mut e.props, "eid", i);
    }
    (nodes, edges)
}

fn set(props: &mut [(String, Value)], key: &str, n: usize) {
    let p = props
        .iter_mut()
        .find(|(k, _)| k == key)
        .expect("a numbering");
    p.1 = Value::Int(n as i64);
}

/// The properties of `props` other than `uid`, in their annotated form.
fn raw_props(props: &[(String, Value)]) -> serde_json::Map<String, serde_json::Value> {
    props
        .iter()
        .filter(|(k, _)| k != "uid")
        .map(|(k, v)| (k.clone(), annotated(v, &NoContents).into()))
        .collect()
}

/// Writes the generated graph as 1 to 4 source files in `dir`: each node
/// in one file, a quarter of them also in another (duplicates the merge
/// removes), each edge in one file, often apart from its nodes. Returns
/// the converter and the sources.
fn write_sources(
    rng: &mut ChaCha8Rng,
    dir: &Path,
    nodes: &[GenNode],
    edges: &[GenEdge],
) -> (GenConverter, Vec<Source>) {
    let n_sources = rng.random_range(1..=4usize);
    let mut lines = vec![String::new(); n_sources];
    let uid = |i: usize| nodes[i].props.iter().any(|(k, _)| k == "uid").then_some(i);
    for (i, node) in nodes.iter().enumerate() {
        let line = serde_json::json!({
            "uid": uid(i).expect("a uid"),
            "labels": node.labels,
            "props": raw_props(&node.props),
        })
        .to_string();
        let s = rng.random_range(0..n_sources);
        lines[s].push_str(&line);
        lines[s].push('\n');
        if n_sources > 1 && rng.random_bool(0.25) {
            let t = (s + rng.random_range(1..n_sources)) % n_sources;
            lines[t].push_str(&line);
            lines[t].push('\n');
        }
    }
    for e in edges {
        let line = serde_json::json!({
            "src": e.src, "dst": e.dst, "type": e.ty, "props": raw_props(&e.props),
        })
        .to_string();
        let s = rng.random_range(0..n_sources);
        lines[s].push_str(&line);
        lines[s].push('\n');
    }
    std::fs::create_dir_all(dir).expect("create the source directory");
    let sources = lines
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let path = dir.join(format!("s{i}.jsonl"));
            std::fs::write(&path, text).expect("write a source");
            Source {
                path,
                key: format!("gen-{:X}", murmur3(text.as_bytes())),
                checksum: None,
            }
        })
        .collect();
    let cols = |props: &mut dyn Iterator<Item = &String>| -> Vec<String> {
        props
            .filter(|k| *k != "uid")
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let conv = GenConverter {
        node_cols: cols(&mut nodes.iter().flat_map(|n| n.props.iter().map(|p| &p.0))),
        edge_cols: cols(&mut edges.iter().flat_map(|e| e.props.iter().map(|p| &p.0))),
    };
    (conv, sources)
}

/// The digest of the generated graph itself: what both paths must give.
fn expected(nodes: &[GenNode], edges: &[GenEdge]) -> GraphDigest {
    let ns: Vec<_> = nodes
        .iter()
        .map(|n| (n.labels.clone(), n.props.clone()))
        .collect();
    let es: Vec<_> = edges
        .iter()
        .map(|e| (e.src, e.dst, e.ty.clone(), e.props.clone()))
        .collect();
    GraphDigest::of(&ns, &es)
}

/// The number of weakly connected components of the generated graph.
fn components(nodes: &[GenNode], edges: &[GenEdge]) -> usize {
    let mut parent: Vec<usize> = (0..nodes.len()).collect();
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    for e in edges {
        let (a, b) = (find(&mut parent, e.src), find(&mut parent, e.dst));
        parent[a] = b;
    }
    (0..nodes.len())
        .filter(|&i| find(&mut parent, i) == i)
        .count()
}

/// Every file of `dir` with its bytes, sorted by name, subdirectories
/// left out.
fn files_of(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .expect("list")
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).expect("read"),
            )
        })
        .collect();
    out.sort();
    out
}

/// The rows of each table of `set`, without headers.
fn rows_of(p: &Prepared, set: &CsvSet) -> Vec<Vec<Vec<String>>> {
    p.tables
        .iter()
        .enumerate()
        .map(|(t, table)| {
            if set.rows[t] == 0 {
                return Vec::new();
            }
            let mut r = csv::Reader::from_path(set.dir.join(format!("{}.csv", table.name)))
                .expect("open a table");
            let rows: Vec<Vec<String>> = r
                .records()
                .map(|rec| rec.expect("a row").iter().map(str::to_owned).collect())
                .collect();
            assert_eq!(rows.len() as u64, set.rows[t], "ROWS of {}", table.name);
            rows
        })
        .collect()
}

/// A directory for a test's generated sources, caches and import reports:
/// under `/tmp`, outside `/tmp/lpgram`, which holds graph data files only,
/// and outside the repository; removed when dropped.
fn work_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("lpg-datasets-test-")
        .tempdir()
        .expect("a work directory")
}

// ---------------------------------------------------------------------
// Preparation, its cache and the partitions.
// ---------------------------------------------------------------------

lpg_test! {
    /// rmp #108: the preparation of several sources gives the same merged
    /// files on 1 and 8 threads; the merge removes the duplicate nodes and
    /// keeps every edge; a second preparation reuses every cached source
    /// and the merge; a changed source is converted again alone.
    fn the_preparation_is_deterministic_and_reuses_its_cache(ctx) {
        let work = work_dir();
        for i in 0..ctx.at_least(5) {
            let mut rng = ctx.stream(&format!("dataset-{i}"));
            let (nodes, edges) = generate(&mut rng);
            let dir = work.path().join(format!("d{i}"));
            let (conv, sources) = write_sources(&mut rng, &dir.join("src"), &nodes, &edges);
            let one = prepare_with(&dir.join("c1"), &conv, &sources, 1).expect("prepare on 1");
            let eight = prepare_with(&dir.join("c8"), &conv, &sources, 8).expect("prepare on 8");
            assert_eq!(files_of(&one.merged.dir), files_of(&eight.merged.dir));
            // The cache is keyed by content: sources with equal text (two
            // empty ones, when a small graph leaves a source without lines)
            // share one converted part, so each distinct key converts once.
            let distinct = sources
                .iter()
                .map(|s| s.key.as_str())
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            assert_eq!((one.converted, one.merge_reused), (distinct, false));
            let tables = conv.tables();
            let count = |kind: fn(&TableKind) -> bool| -> u64 {
                tables
                    .iter()
                    .zip(&one.merged.rows)
                    .filter(|(t, _)| kind(&t.kind))
                    .map(|(_, r)| r)
                    .sum()
            };
            assert_eq!(count(|k| matches!(k, TableKind::Nodes { .. })), nodes.len() as u64);
            assert_eq!(count(|k| matches!(k, TableKind::Edges { .. })), edges.len() as u64);

            let again = prepare(&dir.join("c1"), &conv, &sources).expect("prepare again");
            assert_eq!((again.converted, again.merge_reused), (0, true));
            assert_eq!(again.merged, one.merged);

            let mut changed = sources.clone();
            let extra = "{\"uid\": 100000, \"labels\": [], \"props\": {}}\n";
            let path = dir.join("src").join("changed.jsonl");
            let text = std::fs::read_to_string(&sources[0].path).expect("read") + extra;
            std::fs::write(&path, &text).expect("write");
            changed[0] = Source {
                path,
                key: format!("gen-{:X}", murmur3(text.as_bytes())),
                checksum: None,
            };
            let third = prepare(&dir.join("c1"), &conv, &changed).expect("prepare changed");
            assert_eq!((third.converted, third.merge_reused), (1, false));
            assert_eq!(third.merged.total(), one.merged.total() + 1);
        }
    }
}

lpg_test! {
    /// rmp #108: for *K* from 1 to 8 the node parts hold every merged node
    /// row once and no edge row, in min(*K*, nodes) parts whose sizes
    /// differ by at most one.
    fn the_node_partitions_are_balanced_and_disjoint(ctx) {
        let work = work_dir();
        for i in 0..ctx.at_least(5) {
            let mut rng = ctx.stream(&format!("dataset-{i}"));
            let (nodes, edges) = generate(&mut rng);
            let dir = work.path().join(format!("d{i}"));
            let (conv, sources) = write_sources(&mut rng, &dir.join("src"), &nodes, &edges);
            let p = prepare(&dir.join("cache"), &conv, &sources).expect("prepare");
            let merged = rows_of(&p, &p.merged);
            for k in 1..=MAX_INGEST_SESSIONS {
                let parts = p.node_partitions(k).expect("node partitions");
                assert_eq!(parts.len(), k.min(nodes.len()), "K = {k}");
                let sizes: Vec<u64> = parts.iter().map(CsvSet::total).collect();
                let (lo, hi) = (sizes.iter().min().unwrap(), sizes.iter().max().unwrap());
                assert!(hi - lo <= 1, "K = {k}: part sizes {sizes:?}");
                let mut union: Vec<Vec<Vec<String>>> = vec![Vec::new(); p.tables.len()];
                for part in &parts {
                    for (t, rows) in rows_of(&p, part).into_iter().enumerate() {
                        if let TableKind::Edges { .. } = p.tables[t].kind {
                            assert!(rows.is_empty(), "K = {k}: edge rows in a node part");
                        }
                        union[t].extend(rows);
                    }
                }
                for (t, table) in p.tables.iter().enumerate() {
                    if let TableKind::Nodes { .. } = table.kind {
                        // Each node once: the parts' rows are the merged rows.
                        assert_eq!(union[t], merged[t], "table {} with K = {k}", table.name);
                    }
                }
            }
        }
    }
}

/// rmp #108: the edge batches find a node of an ID space by its key
/// property and a label every node table of the space gives; a key
/// column without a property and two spaces of the same key are refused.
#[test]
fn the_edge_rows_find_nodes_by_space_key() {
    let nodes = |name: &str, id: &str, labels: &[&str]| Table {
        name: name.to_owned(),
        kind: TableKind::Nodes {
            labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        },
        header: vec![id.to_owned()],
        dedup: Dedup::Key(1),
    };
    let key = |property: &str, label: Option<&str>| NodeKey {
        property: property.to_owned(),
        label: label.map(str::to_owned),
    };
    let keys = node_keys(&[
        nodes("person", "id:ID(Person)", &["Person", "Agent"]),
        nodes("bot", "id:ID(Person)", &["Agent", "Bot"]),
        nodes("post", "id:ID(Post)", &["Post"]),
        nodes("tag", "name:ID", &[]),
    ])
    .expect("keys");
    assert_eq!(
        keys,
        BTreeMap::from([
            (String::new(), key("name", None)),
            ("Person".to_owned(), key("id", Some("Agent"))),
            ("Post".to_owned(), key("id", Some("Post"))),
        ])
    );
    let err = node_keys(&[nodes("a", ":ID(A)", &["A"])]).expect_err("an unnamed key");
    assert!(err.contains("must name a property"), "{err}");
    let err = node_keys(&[nodes("a", "id:ID(A)", &[]), nodes("b", "id:ID(B)", &[])])
        .expect_err("two spaces of one key");
    assert!(err.contains("cannot tell"), "{err}");
    let err = node_keys(&[nodes("a", "id:ID(A)", &[]), nodes("b", "key:ID(A)", &[])])
        .expect_err("two key properties in one space");
    assert!(err.contains("key properties"), "{err}");
}

/// rmp #172: an edge batch becomes one `FOR` statement per edge shape
/// (endpoint labels and keys, type, property keys), in order of each
/// shape's first edge; its parameter is the list of the shape's edges as
/// records `{s, e, p0, …}`, in batch order.
#[test]
fn an_edge_batch_is_one_for_statement_per_shape() {
    let person = Arc::new(NodeKey {
        property: "id".to_owned(),
        label: Some("Person".to_owned()),
    });
    let tag = Arc::new(NodeKey {
        property: "name".to_owned(),
        label: None,
    });
    let row = |i: i64| EdgeRow {
        start: (person.clone(), Value::Int(i)),
        end: if i % 2 == 0 {
            (person.clone(), Value::Int(i + 1))
        } else {
            (tag.clone(), Value::string(&format!("t {i}")))
        },
        ty: Arc::from(if i % 2 == 0 { "KNOWS" } else { "HAS" }),
        props: if i % 3 == 0 {
            vec![("since".to_owned(), Value::Int(2000 + i))]
        } else {
            Vec::new()
        },
    };
    let record = |fields: Vec<(&str, Value)>| {
        Value::Record(
            fields
                .into_iter()
                .map(|(n, v)| (Arc::from(n), v))
                .collect::<Vec<_>>()
                .into(),
        )
    };
    let st = batch_statements("/g", &[row(0), row(1)]);
    assert_eq!(
        st,
        vec![
            (
                "USE /g FOR r IN $rows MATCH (a:`Person` {`id`: r.s}), (b:`Person` {`id`: r.e}) \
                 INSERT (a)-[:`KNOWS` {`since`: r.p0}]->(b)"
                    .to_owned(),
                Parameters::from([(
                    "rows".to_owned(),
                    Value::List(
                        vec![record(vec![
                            ("s", Value::Int(0)),
                            ("e", Value::Int(1)),
                            ("p0", Value::Int(2000)),
                        ])]
                        .into()
                    )
                )])
            ),
            (
                "USE /g FOR r IN $rows MATCH (a:`Person` {`id`: r.s}), (b {`name`: r.e}) \
                 INSERT (a)-[:`HAS`]->(b)"
                    .to_owned(),
                Parameters::from([(
                    "rows".to_owned(),
                    Value::List(
                        vec![record(vec![
                            ("s", Value::Int(1)),
                            ("e", Value::string("t 1")),
                        ])]
                        .into()
                    )
                )])
            ),
        ]
    );
    // Every edge once, each shape's edges in batch order, at most one
    // statement per shape (four shapes here).
    for n in [1i64, 7, 200] {
        let rows: Vec<EdgeRow> = (0..n).map(row).collect();
        let st = batch_statements("/g", &rows);
        assert!(st.len() <= 4, "n = {n}");
        let mut seen = Vec::new();
        for (_, params) in &st {
            let Some(Value::List(l)) = params.get("rows") else {
                panic!("a list of rows")
            };
            let starts: Vec<i64> = l
                .iter()
                .map(|r| match r {
                    Value::Record(f) => match f[0].1 {
                        Value::Int(i) => i,
                        _ => panic!("an integer start"),
                    },
                    _ => panic!("a record"),
                })
                .collect();
            assert!(
                starts.windows(2).all(|w| w[0] < w[1]),
                "n = {n}: batch order"
            );
            seen.extend(starts);
        }
        seen.sort_unstable();
        assert_eq!(seen, (0..n).collect::<Vec<_>>(), "n = {n}");
    }
}

// ---------------------------------------------------------------------
// The external merge (rmp #109 FINDING 1239).
// ---------------------------------------------------------------------

/// The merge before rmp #109's external sort, kept as the reference the
/// external merge must equal byte for byte: each table's rows of every
/// source read into memory, sorted by key (stably), deduplicated, filtered
/// for dangling endpoints, and written.
fn reference_merge(tmp: &Path, tables: &[Table], part_dirs: &[PathBuf], drop_dangling: bool) {
    let read = |path: &Path| -> Vec<Vec<String>> {
        let mut r = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(false)
            .from_path(path)
            .expect("open");
        r.records()
            .map(|rec| rec.expect("a row").iter().map(str::to_owned).collect())
            .collect()
    };
    let mut counts = vec![0u64; tables.len()];
    let mut dropped = vec![0u64; tables.len()];
    let mut ids: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let is_nodes = |t: &Table| matches!(t.kind, TableKind::Nodes { .. });
    let order = (0..tables.len())
        .filter(|&t| is_nodes(&tables[t]))
        .chain((0..tables.len()).filter(|&t| !is_nodes(&tables[t])));
    for t in order {
        let table = &tables[t];
        let mut tagged: Vec<(usize, Vec<String>)> = Vec::new();
        for (s, dir) in part_dirs.iter().enumerate() {
            tagged.extend(
                read(&dir.join(format!("t{t}.csv")))
                    .into_iter()
                    .map(|r| (s, r)),
            );
        }
        let mut rows: Vec<Vec<String>> = match table.dedup {
            Dedup::Key(n) => {
                tagged.sort_by(|a, b| a.1[..n].cmp(&b.1[..n]));
                tagged.dedup_by(|later, first| later.1[..n] == first.1[..n]);
                tagged.into_iter().map(|(_, r)| r).collect()
            }
            Dedup::Latest(n) => {
                tagged.sort_by(|a, b| {
                    a.1[..n]
                        .cmp(&b.1[..n])
                        .then(b.0.cmp(&a.0))
                        .then_with(|| a.1.cmp(&b.1))
                });
                tagged.dedup_by(|later, first| later.1[..n] == first.1[..n]);
                tagged.into_iter().map(|(_, r)| r).collect()
            }
            Dedup::None => {
                let mut rows: Vec<Vec<String>> = tagged.into_iter().map(|(_, r)| r).collect();
                rows.sort_unstable();
                rows
            }
        };
        if drop_dangling {
            if is_nodes(table) {
                let space = id_space(&table.header[0], ":ID").expect("checked");
                ids.entry(space.to_owned())
                    .or_default()
                    .extend(rows.iter().map(|r| r[0].clone()));
            } else {
                let start = id_space(&table.header[0], ":START_ID").expect("checked");
                let end = id_space(&table.header[1], ":END_ID").expect("checked");
                let known = |space: &str, id: &str| ids.get(space).is_some_and(|s| s.contains(id));
                let before = rows.len();
                rows.retain(|r| known(start, &r[0]) && known(end, &r[1]));
                dropped[t] = (before - rows.len()) as u64;
            }
        }
        counts[t] = rows.len() as u64;
        if !rows.is_empty() {
            let mut w =
                csv::Writer::from_path(tmp.join(format!("{}.csv", table.name))).expect("create");
            w.write_record(&table.header).expect("write");
            for r in &rows {
                w.write_record(r).expect("write");
            }
            w.flush().expect("flush");
        }
    }
    let text = |c: &[u64]| c.iter().map(|r| format!("{r}\n")).collect::<String>();
    std::fs::write(tmp.join("DROPPED"), text(&dropped)).expect("write");
    std::fs::write(tmp.join("ROWS"), text(&counts)).expect("write");
}

/// A field of the merge test: short, often equal to another, sometimes
/// empty or holding the CSV delimiter, a quote, a line break or a
/// non-ASCII character, so that the run files' CSV must round-trip it.
fn merge_field(rng: &mut ChaCha8Rng, domain: u32) -> String {
    let base = format!("k{}", rng.random_range(0..domain));
    match rng.random_range(0..12) {
        0 => String::new(),
        1 => format!("{base},x"),
        2 => format!("\"{base}\""),
        3 => format!("{base}\nline"),
        4 => format!("{base} ç"),
        _ => base,
    }
}

/// The tables of the merge test: one node table per deduplication rule,
/// two in one ID space, and edge tables with and without a key.
fn merge_tables() -> Vec<Table> {
    let nodes = |name: &str, id: &str, dedup: Dedup| Table {
        name: name.to_owned(),
        kind: TableKind::Nodes {
            labels: vec![name.to_owned()],
        },
        header: vec![id.to_owned(), "a".to_owned(), "b".to_owned()],
        dedup,
    };
    let edges = |name: &str, dedup: Dedup| Table {
        name: name.to_owned(),
        kind: TableKind::Edges {
            ty: name.to_owned(),
        },
        header: vec![
            ":START_ID(A)".to_owned(),
            ":END_ID(B)".to_owned(),
            "w".to_owned(),
        ],
        dedup,
    };
    vec![
        nodes("a1", "id:ID(A)", Dedup::Key(1)),
        nodes("a2", "id:ID(A)", Dedup::None),
        nodes("b1", "id:ID(B)", Dedup::Latest(1)),
        nodes("b2", "id:ID(B)", Dedup::Latest(2)),
        edges("e1", Dedup::None),
        edges("e2", Dedup::Key(2)),
    ]
}

lpg_test! {
    /// rmp #109: the external merge writes the files of the in-memory
    /// merge it replaced, byte for byte (rows, `ROWS`, `DROPPED`), for
    /// every deduplication rule and with `drop_dangling`, whether the
    /// tables fit one run or spill to many runs merged in several passes;
    /// it leaves no run file behind.
    fn the_external_merge_equals_the_in_memory_merge(ctx) {
        let tables = merge_tables();
        let work = work_dir();
        for i in 0..ctx.at_least(6) {
            let mut rng = ctx.stream(&format!("merge-{i}"));
            let dir = work.path().join(format!("d{i}"));
            let domain = rng.random_range(1..=200);
            let sources = rng.random_range(1..=5);
            let mut parts = Vec::new();
            for s in 0..sources {
                let part = dir.join(format!("s{s}"));
                std::fs::create_dir_all(&part).expect("create");
                for (t, table) in tables.iter().enumerate() {
                    let mut w = csv::Writer::from_path(part.join(format!("t{t}.csv"))).expect("create");
                    for _ in 0..rng.random_range(0..300) {
                        let row: Vec<String> =
                            (0..table.header.len()).map(|_| merge_field(&mut rng, domain)).collect();
                        w.write_record(&row).expect("write");
                    }
                    w.flush().expect("flush");
                }
                parts.push(part);
            }
            for drop_dangling in [false, true] {
                let want = dir.join(format!("want-{drop_dangling}"));
                std::fs::create_dir(&want).expect("create");
                reference_merge(&want, &tables, &parts, drop_dangling);
                let tiny = SortLimits {
                    run_bytes: rng.random_range(1..4096),
                    fan_in: rng.random_range(2..=4),
                };
                for limits in [SortLimits::DEFAULT, tiny] {
                    let got = dir.join(format!("got-{drop_dangling}-{}", limits.run_bytes));
                    std::fs::create_dir(&got).expect("create");
                    merge(&got, &tables, &parts, drop_dangling, limits).expect("merge");
                    assert_eq!(
                        files_of(&got),
                        files_of(&want),
                        "dataset {i}, drop_dangling {drop_dangling}, {limits:?}"
                    );
                    let left: Vec<_> = std::fs::read_dir(&got).expect("list").flatten()
                        .filter(|e| e.path().is_dir()).map(|e| e.file_name()).collect();
                    assert!(left.is_empty(), "run directories left: {left:?}");
                }
            }
        }
    }
}

lpg_test! {
    /// rmp #109: the edge reader streams each of *K* shares in batches of
    /// at most `batch` edges, every batch full but the share's last, and
    /// the shares in order are every edge once, in table and row order,
    /// as one read of all edges gives them.
    fn the_edge_reader_streams_each_share_in_batches(ctx) {
        let work = work_dir();
        let mut rng = ctx.stream("dataset");
        let (nodes, edges) = generate(&mut rng);
        let (conv, sources) = write_sources(&mut rng, &work.path().join("src"), &nodes, &edges);
        let p = prepare(&work.path().join("cache"), &conv, &sources).expect("prepare");
        let reader = EdgeReader::new(&p).expect("a reader");
        assert_eq!(reader.len(), edges.len() as u64);
        let mut all = Vec::new();
        reader
            .read(0..reader.len(), usize::MAX, &mut |b| {
                all.extend(b);
                true
            })
            .expect("read every edge");
        assert_eq!(all.len(), edges.len());
        let n = reader.len();
        for k in 1..=MAX_INGEST_SESSIONS as u64 {
            let batch = rng.random_range(1..=64);
            let mut joined = Vec::new();
            for i in 0..k {
                let range = n * i / k..n * (i + 1) / k;
                let mut sizes = Vec::new();
                reader
                    .read(range.clone(), batch, &mut |b| {
                        sizes.push(b.len());
                        joined.extend(b);
                        true
                    })
                    .expect("read a share");
                let len = usize::try_from(range.end - range.start).expect("a count");
                assert_eq!(sizes.iter().sum::<usize>(), len, "K {k} share {i}");
                assert_eq!(sizes.len(), len.div_ceil(batch), "K {k} share {i}: {sizes:?}");
                assert!(sizes.iter().all(|&s| s <= batch), "K {k} share {i}: {sizes:?}");
            }
            // Compared by their debug form: a NaN property equals itself.
            assert!(
                format!("{joined:?}") == format!("{all:?}"),
                "K {k}: the shares are not the edges in order"
            );
        }
        // A sink that stops ends the read after its batch.
        let mut seen = 0;
        reader
            .read(0..n, 1, &mut |b| {
                seen += b.len();
                false
            })
            .expect("a stopped read");
        assert_eq!(seen, usize::from(n > 0));
    }
}

lpg_test! {
    /// rmp #108: a catalogue source whose content fails its checksum is
    /// not converted, and its cache directory is not created.
    fn a_source_that_fails_its_checksum_is_not_prepared(ctx) {
        let work = work_dir();
        let mut rng = ctx.stream("dataset");
        let (nodes, edges) = generate(&mut rng);
        let (conv, mut sources) = write_sources(&mut rng, &work.path().join("src"), &nodes, &edges);
        sources[0].checksum = Some(Checksum::Sha256("0".repeat(64)));
        let err = prepare(&work.path().join("cache"), &conv, &sources).expect_err("refused");
        assert!(err.contains("fails its checksum"), "{err}");
        let root = work.path().join("cache").join("prepared").join(conv.id());
        let left: Vec<String> = std::fs::read_dir(&root)
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        assert!(
            !left.iter().any(|n| n == &format!("source-{}", sources[0].key)),
            "{left:?}"
        );
        assert!(!left.iter().any(|n| n.starts_with('.')), "a temporary directory is left: {left:?}");
    }
}

lpg_test! {
    /// rmp #515: keys longer than a file name, equal but for their end, give
    /// each source a directory of its own, which is found again.
    fn long_source_keys_have_directories_of_their_own(ctx) {
        let work = work_dir();
        let mut rng = ctx.stream("dataset");
        let (nodes, edges) = generate(&mut rng);
        let (conv, mut sources) = write_sources(&mut rng, &work.path().join("src"), &nodes, &edges);
        let n = sources.len();
        for (i, s) in sources.iter_mut().enumerate() {
            s.key = format!("{}/part-{i}", "initial_snapshot/".repeat(30));
        }
        let cache = work.path().join("cache");
        let p = prepare(&cache, &conv, &sources).expect("prepared");
        assert_eq!(p.converted, n);
        let again = prepare(&cache, &conv, &sources).expect("prepared again");
        assert_eq!((again.converted, again.merge_reused), (0, true));
        assert_eq!(again.merged.total(), p.merged.total());
    }
}

// ---------------------------------------------------------------------
// The equivalence of the bulk and parallel paths.
// ---------------------------------------------------------------------

/// Generated dataset `i` of the acceptance check: one with a single giant
/// weakly connected component when `i % 4 == 3` ([`generate_giant`]),
/// else 1 to 5 independent graphs ([`generate`]).
fn dataset(rng: &mut ChaCha8Rng, i: u32) -> (Vec<GenNode>, Vec<GenEdge>) {
    if i % 4 == 3 {
        let (nodes, edges) = generate_giant(rng);
        assert_eq!(components(&nodes, &edges), 1, "dataset {i}: one component");
        (nodes, edges)
    } else {
        generate(rng)
    }
}

/// The generated datasets `seeds` of the acceptance check below, each
/// loaded into a new database: the bulk path (`FastLoad`) must give the
/// generated graph's digest, and the parallel path with each *K* from 1
/// to 8 the bulk path's digest, its edges spread over every one of the
/// *K* sessions when there are at least *K* edges. The edge batch size is
/// drawn in 8 to 32, so a session runs one or several batches. Imports
/// must succeed, so the cranky accountant and the extreme memory caps are
/// suppressed.
async fn equivalence_over(ctx: &mut crate::test_support::TestContext, seeds: std::ops::Range<u32>) {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let work = work_dir();
    let ks: Vec<usize> = (1..=MAX_INGEST_SESSIONS).collect();
    let (mut retries, mut peak) = (0, 0);
    for i in seeds {
        let mut rng = ctx.stream(&format!("dataset-{i}"));
        let (nodes, edges) = dataset(&mut rng, i);
        let dir = work.path().join(format!("d{i}"));
        let (conv, sources) = write_sources(&mut rng, &dir.join("src"), &nodes, &edges);
        let p = prepare(&dir.join("cache"), &conv, &sources).expect("prepare");
        let reports = dir.join("reports");
        std::fs::create_dir(&reports).expect("create the report directory");
        // At least 8 edges per batch: a run at the spill quota override
        // 0 opens files for each statement and keeps them to its end, so
        // smaller batches could reach the open-handle limit (rmp #108
        // FINDING).
        let opts = ParallelOptions {
            batch: rng.random_range(8..=32),
            node_batch: None,
            key_index: false,
            interference: None,
            retry_seed: ctx.stream(&format!("retry-{i}")).random(),
        };
        let db = ctx.new_dataset_database(Tier::Quick).await;
        let what = format!("dataset {i} (batch {})", opts.batch);
        let eq = check_equivalence(&db, &p, &ks, &opts, &reports, &what).await;
        assert_eq!(
            eq.digest,
            expected(&nodes, &edges),
            "dataset {i}: the bulk path's graph differs from the generated graph"
        );
        retries += eq
            .parallel
            .iter()
            .map(|(_, s)| s.node_retries + s.edge_retries)
            .sum::<u64>();
        peak = peak.max(eq.peak_bytes);
        db.close().await.expect("close");
    }
    eprintln!(
        "NOTE: parallel retries {retries}, peak database space {peak} bytes, {} open handles",
        ctx.life.handles.count()
    );
}

/// Declares one acceptance test per generated dataset
/// ([`equivalence_over`]).
macro_rules! equivalence_tests {
    ($($name:ident = $i:literal),+ $(,)?) => {
        $(
            lpg_test! {
                #[doc = concat!("Dataset ", stringify!($i), " of the acceptance check ([`equivalence_over`]).")]
                async fn $name(ctx) {
                    equivalence_over(ctx, $i..$i + 1).await;
                }
            }
        )+
    };
}

// rmp #108 acceptance: bulk and parallel ingestion give equal digests over
// 20 seeds and K from 1 to 8, datasets 3, 7, 11, 15 and 19 with one giant
// connected component ([`dataset`]): one test per generated dataset, so that each
// test stays under the framework's open-handle limit (`HANDLE_LIMIT`):
// `FaultStorage` keeps every handle it opened until the end of the test,
// and a test at the spill quota override 0 spills at every chance.
equivalence_tests!(
    bulk_and_parallel_ingestion_are_equal_on_dataset_0 = 0,
    bulk_and_parallel_ingestion_are_equal_on_dataset_1 = 1,
    bulk_and_parallel_ingestion_are_equal_on_dataset_2 = 2,
    bulk_and_parallel_ingestion_are_equal_on_dataset_3 = 3,
    bulk_and_parallel_ingestion_are_equal_on_dataset_4 = 4,
    bulk_and_parallel_ingestion_are_equal_on_dataset_5 = 5,
    bulk_and_parallel_ingestion_are_equal_on_dataset_6 = 6,
    bulk_and_parallel_ingestion_are_equal_on_dataset_7 = 7,
    bulk_and_parallel_ingestion_are_equal_on_dataset_8 = 8,
    bulk_and_parallel_ingestion_are_equal_on_dataset_9 = 9,
    bulk_and_parallel_ingestion_are_equal_on_dataset_10 = 10,
    bulk_and_parallel_ingestion_are_equal_on_dataset_11 = 11,
    bulk_and_parallel_ingestion_are_equal_on_dataset_12 = 12,
    bulk_and_parallel_ingestion_are_equal_on_dataset_13 = 13,
    bulk_and_parallel_ingestion_are_equal_on_dataset_14 = 14,
    bulk_and_parallel_ingestion_are_equal_on_dataset_15 = 15,
    bulk_and_parallel_ingestion_are_equal_on_dataset_16 = 16,
    bulk_and_parallel_ingestion_are_equal_on_dataset_17 = 17,
    bulk_and_parallel_ingestion_are_equal_on_dataset_18 = 18,
    bulk_and_parallel_ingestion_are_equal_on_dataset_19 = 19,
);

lpg_test! {
    /// rmp #108: an edge batch whose commit fails with a serialization
    /// conflict (25N11) is run again, and the graph still equals the bulk
    /// path's. For each *K* from 1 to 8, before one batch of 4 edges
    /// commits, another session commits `SET n.uid = n.uid` on a node that
    /// is not an endpoint of the batch: a write into what the batch's
    /// `MATCH` read, by scanning the nodes, and so a conflict at its
    /// validation (TS-15), with no change to the graph's content. The
    /// dataset has one giant component.
    async fn an_edge_batch_that_fails_with_a_serialization_conflict_is_retried(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        let work = work_dir();
        let mut rng = ctx.stream("dataset");
        let (nodes, edges) = generate_giant(&mut rng);
        let (conv, sources) = write_sources(&mut rng, &work.path().join("src"), &nodes, &edges);
        let p = prepare(&work.path().join("cache"), &conv, &sources).expect("prepare");
        let reports = work.path().join("reports");
        std::fs::create_dir(&reports).expect("create the report directory");
        let node_count = nodes.len() as i64;
        // 4 edges have at most 8 endpoints; the graph has at least 9 nodes.
        let retry_seed: u64 = ctx.stream("retry").random();
        let opts = ParallelOptions {
            batch: 4,
            node_batch: None,
            key_index: false,
            retry_seed,
            interference: Some(Arc::new(move |graph: &str, batch: &[EdgeRow]| {
                let ends: Vec<&Value> = batch.iter().flat_map(|r| [&r.start.1, &r.end.1]).collect();
                let uid = (0..node_count)
                    .find(|u| !ends.contains(&&Value::Int(*u)))
                    .expect("a node that is not an endpoint of the batch");
                let mut params = Parameters::new();
                params.insert("v".to_owned(), Value::Int(uid));
                (format!("USE {graph} MATCH (n {{uid: $v}}) SET n.uid = n.uid"), params)
            })),
        };
        let ks: Vec<usize> = (1..=MAX_INGEST_SESSIONS).collect();
        let db = ctx.new_dataset_database(Tier::Quick).await;
        let eq = check_equivalence(&db, &p, &ks, &opts, &reports, "the conflict dataset").await;
        assert_eq!(eq.digest, expected(&nodes, &edges));
        for (k, sum) in &eq.parallel {
            assert!(sum.edge_retries >= 1, "K = {k}: no edge batch was retried: {sum:?}");
        }
        eprintln!(
            "NOTE: edge retries per K {:?}",
            eq.parallel.iter().map(|(k, s)| (*k, s.edge_retries)).collect::<Vec<_>>()
        );
        db.close().await.expect("close");
    }
}

// ---------------------------------------------------------------------
// The catalogue, the cache and the tiers.
// ---------------------------------------------------------------------

/// rmp #108: the repository's catalogue is valid and lists the files of
/// sprint 9 DECISION 99 and 103: Portal BASE (contracts, announcements and
/// modifications of 2012 to 2026, entities; SHA-1, `other-pd`), LDBC SNB
/// SF0.1 with the validation parameters and SF1, and Graphalytics' 14
/// small graphs, wiki-Talk, kgs and dota-league (SHA-256). rmp #515 adds
/// LDBC SNB Business Intelligence SF1 and its parameters.
#[test]
fn the_catalogue_is_valid_and_lists_the_datasets_of_decisions_99_and_103() {
    let c = Catalogue::load();
    let datasets: BTreeSet<&str> = c.files.iter().map(|e| e.dataset.as_str()).collect();
    assert_eq!(
        datasets,
        BTreeSet::from(["graphalytics", "portal-base", "snb", "snb-bi"])
    );
    let names = |ds: &str, tier: Tier| -> Vec<&str> {
        c.files
            .iter()
            .filter(|e| e.dataset == ds && e.tier == tier)
            .map(|e| e.name.as_str())
            .collect()
    };
    assert_eq!(names("portal-base", Tier::Quick), ["contratos2012.zip"]);
    let full = names("portal-base", Tier::Full);
    for (stem, ext) in [
        ("contratos", "zip"),
        ("anuncios", "json"),
        ("modcontrats", "json"),
    ] {
        for year in 2012..=2026 {
            let name = format!("{stem}{year}.{ext}");
            assert!(
                name == "contratos2012.zip" || full.contains(&name.as_str()),
                "{name}"
            );
        }
    }
    assert!(full.contains(&"entidades.json"));
    assert_eq!(full.len(), 14 + 15 + 15 + 1);
    let mut quick = names("graphalytics", Tier::Quick);
    quick.sort_unstable();
    let mut want: Vec<String> = ["example-directed", "example-undirected"]
        .map(str::to_owned)
        .to_vec();
    for k in ["bfs", "cdlp", "lcc", "pr", "sssp", "wcc"] {
        for d in ["directed", "undirected"] {
            want.push(format!("test-{k}-{d}"));
        }
    }
    let want: Vec<String> = want.into_iter().map(|n| format!("{n}.tar.zst")).collect();
    assert_eq!(quick, want);
    assert_eq!(
        names("graphalytics", Tier::Full),
        ["dota-league.tar.zst", "kgs.tar.zst", "wiki-Talk.tar.zst"]
    );
    assert_eq!(
        names("snb", Tier::Quick),
        [
            "social_network-sf0.1-CsvComposite-LongDateFormatter.tar.zst",
            "validation_params-interactive-v1.0.0-sf0.1-to-sf10.tar.zst"
        ]
    );
    assert_eq!(
        names("snb", Tier::Monster),
        ["social_network-sf1-CsvComposite-LongDateFormatter.tar.zst"]
    );
    assert_eq!(
        names("snb-bi", Tier::Monster),
        [
            "bi-sf1-composite-projected-fk-with-quotes-without-headers.tar.zst",
            "ldbc-snb-bi-parameters-sf1-to-sf30000.zip"
        ]
    );
    for e in &c.files {
        match e.dataset.as_str() {
            "portal-base" => {
                assert!(matches!(e.checksum, Checksum::Sha1(_)), "{}", e.name);
                assert_eq!(e.licence, "other-pd");
                assert!(e.url.starts_with("https://dados.gov.pt/"), "{}", e.url);
            }
            _ => {
                assert!(
                    matches!(e.checksum, Checksum::Sha256(_) | Checksum::Pending),
                    "{}",
                    e.name
                );
                assert!(
                    e.url.starts_with("https://datasets.ldbcouncil.org/"),
                    "{}",
                    e.url
                );
            }
        }
    }
    // The small Graphalytics graphs were fetched and pinned (2026-12-11).
    assert!(
        c.files("graphalytics", Tier::Quick)
            .iter()
            .all(|e| matches!(e.checksum, Checksum::Sha256(_)))
    );
}

/// rmp #108: the catalogue parser refuses each kind of invalid entry.
#[test]
fn the_catalogue_parser_refuses_invalid_entries() {
    let entry = |name: &str, url: &str, tier: &str, checksum: &str, size: i64| {
        format!(
            r#"{{"files": [{{"name": "{name}", "dataset": "d", "tier": "{tier}", "url": "{url}",
            "checksum": "{checksum}", "size": {size}, "licence": "l", "source": "s",
            "verified": "v"}}]}}"#
        )
    };
    let sha = format!("sha256:{}", "a".repeat(64));
    assert!(Catalogue::parse(&entry("f.zst", "https://x/f.zst", "quick", &sha, 1)).is_ok());
    for (text, why) in [
        (entry("f.zst", "http://x/f.zst", "quick", &sha, 1), "https"),
        (entry("f.zst", "https://x/g.zst", "quick", &sha, 1), "name"),
        (entry("f.zst", "https://x/f.zst", "huge", &sha, 1), "tier"),
        (
            entry("f.zst", "https://x/f.zst", "quick", "md5:00", 1),
            "checksum",
        ),
        (
            entry(
                "f.zst",
                "https://x/f.zst",
                "quick",
                &format!("sha1:{}", "A".repeat(40)),
                1,
            ),
            "case",
        ),
        (entry("f.zst", "https://x/f.zst", "quick", &sha, 0), "size"),
        (entry(".f", "https://x/.f", "quick", &sha, 1), "plain name"),
        ("{}".to_owned(), "files"),
    ] {
        assert!(Catalogue::parse(&text).is_err(), "{why}: {text}");
    }
    let one = entry("f.zst", "https://x/f.zst", "quick", &sha, 1);
    let item = &one[one.find('[').expect("a list") + 1..one.rfind(']').expect("a list")];
    let two = format!(r#"{{"files": [{item}, {item}]}}"#);
    let err = Catalogue::parse(&two).expect_err("a duplicate name");
    assert!(err.contains("not unique"), "{err}");
}

/// rmp #108: the checksums are checked with `sha1sum` and `sha256sum`
/// (FIPS 180-4 test vectors for "abc"), and a pending one never verifies.
#[test]
fn checksums_verify_known_digests_and_refuse_others() {
    let work = work_dir();
    let path = work.path().join("abc");
    std::fs::write(&path, "abc").unwrap();
    let sha1 = Checksum::Sha1("a9993e364706816aba3e25717850c26c9cd0d89d".to_owned());
    let sha256 = Checksum::Sha256(
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_owned(),
    );
    sha1.verify(&path).expect("SHA-1 of abc");
    sha256.verify(&path).expect("SHA-256 of abc");
    std::fs::write(&path, "abd").unwrap();
    assert!(
        sha1.verify(&path)
            .unwrap_err()
            .contains("fails its checksum")
    );
    assert!(
        sha256
            .verify(&path)
            .unwrap_err()
            .contains("fails its checksum")
    );
    assert!(
        Checksum::Pending
            .verify(&path)
            .unwrap_err()
            .contains("pending")
    );
}

/// rmp #108: a missing file, a file of another size and an unpinned
/// checksum fail with the fetch command; present files of the catalogue
/// size are found in `<cache>/<dataset>/<name>`.
#[test]
fn cached_files_fail_with_the_fetch_command() {
    let sha = format!("sha256:{}", "a".repeat(64));
    let text = format!(
        r#"{{"files": [
        {{"name": "a.zst", "dataset": "d", "tier": "quick", "url": "https://x/a.zst",
          "checksum": "{sha}", "size": 3, "licence": "l", "source": "s", "verified": "v"}},
        {{"name": "b.zst", "dataset": "d", "tier": "full", "url": "https://x/b.zst",
          "checksum": "sha256:pending", "size": 2, "licence": "l", "source": "s", "verified": "v"}}
        ]}}"#
    );
    let c = Catalogue::parse(&text).unwrap();
    let work = work_dir();
    let err = cached_files(&c, work.path(), "d", Tier::Quick).unwrap_err();
    assert!(
        err.contains("missing") && err.contains("`.config/datasets.sh fetch d quick`"),
        "{err}"
    );
    std::fs::create_dir(work.path().join("d")).unwrap();
    std::fs::write(work.path().join("d/a.zst"), "ab").unwrap();
    let err = cached_files(&c, work.path(), "d", Tier::Quick).unwrap_err();
    assert!(err.contains("has 2 bytes, the catalogue 3"), "{err}");
    std::fs::write(work.path().join("d/a.zst"), "abc").unwrap();
    let got = cached_files(&c, work.path(), "d", Tier::Quick).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].path, work.path().join("d/a.zst"));
    std::fs::write(work.path().join("d/b.zst"), "ab").unwrap();
    let err = cached_files(&c, work.path(), "d", Tier::Full).unwrap_err();
    assert!(
        err.contains("pending") && err.contains("fetch d full"),
        "{err}"
    );
    assert!(cached_files(&c, work.path(), "other", Tier::Quick).is_err());
}

/// rmp #108: the tiers follow `LPG_TEST_DATASETS` and `LPG_TEST_MONSTER`
/// (sprint 9 DECISION 130).
#[test]
fn the_tiers_follow_the_variables() {
    use Datasets::{Full, Off, Quick};
    for (datasets, monster, want) in [
        (Off, false, [false, false, false]),
        (Off, true, [false, false, false]),
        (Quick, false, [true, false, false]),
        (Quick, true, [true, false, false]),
        (Full, false, [true, true, false]),
        (Full, true, [true, true, true]),
    ] {
        let got = [Tier::Quick, Tier::Full, Tier::Monster].map(|t| t.enabled(datasets, monster));
        assert_eq!(got, want, "{datasets:?} monster={monster}");
    }
}

/// rmp #108: the cache may not lie under the repository or in
/// `/tmp/lpgram`.
#[test]
fn the_cache_may_not_lie_in_the_repository_or_in_lpgram() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    assert!(check_cache_location(&repo.join("datasets")).is_err());
    assert!(check_cache_location(&repo).is_err());
    assert!(check_cache_location(Path::new("/tmp/lpgram/datasets")).is_err());
    let work = work_dir();
    assert!(check_cache_location(work.path()).is_ok());
}

/// rmp #190: the retry delays of the parallel path. Retry `n` waits 2 ms
/// doubled `n` times, capped at 1 s, drawn within ± 20 % of that from the
/// stream; every delay of 1 000 draws per retry lies in its band and they
/// spread over it; the same seed gives the same delays, another seed other
/// ones.
#[test]
fn retry_delays_double_from_2_ms_to_1_s_with_20_percent_jitter_and_follow_the_seed() {
    use rand::SeedableRng;
    use std::time::Duration;
    let micros = |d: Duration| d.as_micros() as f64;
    let mut rng = ChaCha8Rng::seed_from_u64(1);
    for n in 0..40u32 {
        let base = (2_000.0 * 2f64.powi(n.min(32) as i32)).min(1_000_000.0);
        let draws: Vec<f64> = (0..1_000)
            .map(|_| micros(retry_delay(n, &mut rng)))
            .collect();
        let (lo, hi) = draws
            .iter()
            .fold((f64::MAX, f64::MIN), |(a, b), &x| (a.min(x), b.max(x)));
        assert!(
            lo >= (base * 0.8).floor() && hi <= (base * 1.2).ceil(),
            "retry {n}: {lo}..{hi} outside {base} ± 20 %"
        );
        assert!(
            hi - lo >= base * 0.3,
            "retry {n}: the draws do not spread over the band: {lo}..{hi}"
        );
    }
    let delays = |seed: u64| {
        let mut r = ChaCha8Rng::seed_from_u64(seed);
        (0..20).map(|n| retry_delay(n, &mut r)).collect::<Vec<_>>()
    };
    assert_eq!(delays(7), delays(7));
    assert_ne!(delays(7), delays(8));
    // The schedule doubles until the cap: the 10th retry's band (1.024 s)
    // already lies at the cap.
    assert!(delays(7)[..9].windows(2).all(|w| w[1] > w[0]));
}

/// rmp #108: *K* is drawn from the environment's seed, uniformly in 1 to
/// 8: the same seed gives the same *K*, and every value occurs over 1 000
/// seeds (0 to 999, so the check is exact on every run).
#[test]
fn k_ingestion_sessions_are_seeded_and_cover_1_to_8() {
    let draw = |s| RandomEnv::draw(s, 1, &crate::test_support::env::Overrides::default(), None);
    let mut seen: BTreeMap<usize, u32> = BTreeMap::new();
    for s in 0..1000 {
        let k = draw(s).ingest_sessions;
        assert_eq!(k, draw(s).ingest_sessions);
        *seen.entry(k).or_default() += 1;
    }
    assert_eq!(
        seen.keys().copied().collect::<Vec<_>>(),
        (1..=MAX_INGEST_SESSIONS).collect::<Vec<_>>()
    );
    assert!(draw(7).to_string().contains(" ingest_sessions="));
}

// ---------------------------------------------------------------------
// Dataset tests (group `datasets`): the cached files of each dataset.
// ---------------------------------------------------------------------

/// Checks each cached file of `dataset` up to the `quick` tier against its
/// catalogue checksum.
fn verify_quick(ctx: &mut crate::test_support::TestContext, dataset: &str) {
    for f in ctx.dataset_files(dataset, Tier::Quick) {
        f.entry
            .checksum
            .verify(&f.path)
            .unwrap_or_else(|e| panic!("{e}; run `.config/datasets.sh fetch {dataset} quick`"));
    }
}

lpg_test! {
    /// rmp #108: the `quick` files of Portal BASE are cached and verified.
    group Datasets;
    fn the_quick_files_of_portal_base_are_cached_and_verified(ctx) {
        verify_quick(ctx, "portal-base");
    }
}

lpg_test! {
    /// rmp #108: the `quick` files of LDBC SNB are cached and verified.
    group Datasets;
    fn the_quick_files_of_ldbc_snb_are_cached_and_verified(ctx) {
        verify_quick(ctx, "snb");
    }
}

lpg_test! {
    /// rmp #108: the `quick` files of LDBC Graphalytics are cached and
    /// verified.
    group Datasets;
    fn the_quick_files_of_ldbc_graphalytics_are_cached_and_verified(ctx) {
        verify_quick(ctx, "graphalytics");
    }
}
