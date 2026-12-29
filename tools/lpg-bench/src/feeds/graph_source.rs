//! `GraphSource`: a sprint 9 converted dataset (TS-30 Benchmark framework,
//! Feeds; rmp #118).
//!
//! The sprint 9 dataset harness (`src/test_support/datasets/`, rmp #108 to
//! #111) is `cfg(test)` and tied to lpg's test context, so it cannot be
//! exposed through the `bench` feature without lpg's test dependencies.
//! Instead, each dataset suite writes, after its preparation, a manifest
//! `LPG_DATASETS_DIR/prepared/bench/<dataset>-<part>.json`
//! (`prepare::publish_bench_manifest`): the merged directory of lpg CSV
//! files, the ID type, and each table's file, kind, labels or type, header
//! and rows. This module reads that manifest (rmp #118 DECISION). It holds
//! metadata only and lives in the cache, never in the repository.
//!
//! `graph.source=<dataset>[:part]`: `portal-base:quick|dev|full` (`dev`:
//! the 2025 files and the entities, rmp #211), `snb:quick` (SF0.1) or
//! `snb:monster` (SF1), `graphalytics:<graph>` (`wiki-Talk`, `kgs`,
//! `dota-league` or one of the 14 small graphs); the part defaults to
//! `quick`. The scale ([`super::scale`]) maps a dataset written without a
//! part before this reader sees it. A missing manifest fails with the
//! command that prepares it.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::task::TaskError;

/// The kind of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableKind {
    /// Nodes with these labels.
    Nodes(Vec<String>),
    /// Edges of this type.
    Edges(String),
}

/// One CSV file of a dataset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    /// The table name.
    pub name: String,
    /// Its file in the dataset directory.
    pub file: String,
    /// Nodes or edges.
    pub kind: TableKind,
    /// Its header fields (TS-26 header grammar).
    pub header: Vec<String>,
    /// Its rows.
    pub rows: u64,
}

/// A prepared dataset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphSource {
    /// `<dataset>:<part>`.
    pub name: String,
    /// The directory of its CSV files.
    pub dir: PathBuf,
    /// Whether `:ID` values are integers (`--id-type=INTEGER`), else text.
    pub integer_ids: bool,
    /// Its tables, in manifest order.
    pub tables: Vec<Table>,
    /// Its node count (the rows of its node tables).
    pub nodes: u64,
    /// Its edge count.
    pub edges: u64,
    /// The parameter file in the cache the dataset suite named (for SNB,
    /// the official substitution parameters), if any.
    pub params: Option<PathBuf>,
}

/// Splits `graph.source` into its dataset and part.
#[must_use]
pub fn split_spec(spec: &str) -> (&str, &str) {
    match spec.split_once(':') {
        Some((d, p)) => (d.trim(), p.trim()),
        None => (spec.trim(), "quick"),
    }
}

/// The command that prepares `dataset`'s `part`: the sprint 9 dataset
/// suite that writes its manifest (`.config/datasets-run.sh`).
#[must_use]
pub fn prepare_command(dataset: &str, part: &str) -> String {
    let (filter, tier) = match (dataset, part) {
        ("portal-base", "full") => ("portal_base_full_tier", "full"),
        ("portal-base", "dev") => ("portal_base_dev_set", "full"),
        ("portal-base", _) => ("portal_base_quick_tier", "quick"),
        ("snb", "monster") => ("ldbc_snb_monster_tier", "monster"),
        ("snb", _) => ("ldbc_snb_quick_tier", "quick"),
        ("snb-bi", _) => ("ldbc_bi_sf1", "monster"),
        ("graphalytics", "wiki-Talk" | "kgs" | "dota-league") => ("graphalytics_full_tier", "full"),
        ("graphalytics", _) => ("graphalytics_quick_tier", "quick"),
        _ => ("<unknown dataset>", "quick"),
    };
    format!("LPG_DATASETS_FILTER='test(/{filter}/)' .config/datasets-run.sh {tier}")
}

fn field<'a>(v: &'a Value, k: &str, path: &Path) -> Result<&'a Value, TaskError> {
    v.get(k)
        .ok_or_else(|| TaskError::Fatal(format!("{}: no `{k}`", path.display())))
}

impl GraphSource {
    /// The manifest path of `spec` in `datasets_dir`.
    #[must_use]
    pub fn manifest_path(datasets_dir: &Path, spec: &str) -> PathBuf {
        let (d, p) = split_spec(spec);
        datasets_dir
            .join("prepared/bench")
            .join(format!("{d}-{p}.json"))
    }

    /// Reads the manifest of `spec` and checks that every file it names
    /// exists.
    ///
    /// # Errors
    ///
    /// A missing manifest or file, with the command that prepares the
    /// dataset; a malformed manifest.
    pub fn open(datasets_dir: &Path, spec: &str) -> Result<GraphSource, TaskError> {
        if super::subgraph::is_subgraph(spec) {
            return Err(TaskError::Fatal(format!(
                "graph.source={spec}: a subgraph sample is built by the run \
                 (feeds::subgraph::resolve); this reader takes a whole dataset"
            )));
        }
        let (dataset, part) = split_spec(spec);
        if !matches!(dataset, "portal-base" | "snb" | "snb-bi" | "graphalytics") {
            return Err(TaskError::Fatal(format!(
                "graph.source={spec}: unknown dataset {dataset:?} (portal-base, snb, snb-bi, graphalytics, synthetic)"
            )));
        }
        let path = GraphSource::manifest_path(datasets_dir, spec);
        let text = std::fs::read_to_string(&path).map_err(|e| {
            TaskError::Fatal(format!(
                "dataset {dataset}:{part} is not prepared in {} ({}: {e}); run `{}`",
                datasets_dir.display(),
                path.display(),
                prepare_command(dataset, part)
            ))
        })?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| TaskError::Fatal(format!("{}: {e}", path.display())))?;
        let dir =
            datasets_dir.join(field(&v, "dir", &path)?.as_str().ok_or_else(|| {
                TaskError::Fatal(format!("{}: `dir` is not text", path.display()))
            })?);
        let integer_ids = field(&v, "id_type", &path)?.as_str() == Some("integer");
        let mut tables = Vec::new();
        for t in field(&v, "tables", &path)?.as_array().ok_or_else(|| {
            TaskError::Fatal(format!("{}: `tables` is not a list", path.display()))
        })? {
            let s = |k: &str| -> Result<String, TaskError> {
                Ok(field(t, k, &path)?.as_str().unwrap_or_default().to_owned())
            };
            let kind = match s("kind")?.as_str() {
                "nodes" => TableKind::Nodes(
                    field(t, "labels", &path)?
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default(),
                ),
                "edges" => TableKind::Edges(s("type")?),
                k => {
                    return Err(TaskError::Fatal(format!(
                        "{}: table kind {k:?} is neither nodes nor edges",
                        path.display()
                    )));
                }
            };
            let header = field(t, "header", &path)?
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            tables.push(Table {
                name: s("name")?,
                file: s("file")?,
                kind,
                header,
                rows: field(t, "rows", &path)?.as_u64().unwrap_or(0),
            });
        }
        for t in &tables {
            if t.rows > 0 && !dir.join(&t.file).is_file() {
                return Err(TaskError::Fatal(format!(
                    "dataset {dataset}:{part}: {} is missing; run `{}`",
                    dir.join(&t.file).display(),
                    prepare_command(dataset, part)
                )));
            }
        }
        let count = |nodes: bool| {
            tables
                .iter()
                .filter(|t| matches!(t.kind, TableKind::Nodes(_)) == nodes)
                .map(|t| t.rows)
                .sum()
        };
        Ok(GraphSource {
            name: format!("{dataset}:{part}"),
            nodes: count(true),
            edges: count(false),
            params: v
                .get("params")
                .and_then(Value::as_str)
                .map(|p| datasets_dir.join(p)),
            dir,
            integer_ids,
            tables,
        })
    }

    /// The bulk import request of the whole dataset into `graph` (TS-26),
    /// as the sprint 9 bulk path builds it (`ingest::request`): one input
    /// file per table with rows, labels per node file, a type per edge
    /// file.
    #[must_use]
    pub fn import_request(
        &self,
        graph: &str,
        mode: lpg::ImportMode,
        report_dir: &Path,
        report: &str,
    ) -> lpg::ImportRequest {
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        for t in self.tables.iter().filter(|t| t.rows > 0) {
            let mut f = lpg::InputFile::new(&t.file);
            match &t.kind {
                TableKind::Nodes(labels) => {
                    f.labels.clone_from(labels);
                    nodes.push(f);
                }
                TableKind::Edges(ty) => {
                    f.edge_type = Some(ty.clone());
                    edges.push(f);
                }
            }
        }
        let mut r = lpg::ImportRequest::csv(graph, &self.dir, nodes, edges, report);
        r.mode = mode;
        r.id_type = if self.integer_ids {
            lpg::IdType::Integer
        } else {
            lpg::IdType::String
        };
        r.report_location = report_dir.to_path_buf();
        r
    }
}
