//! The files of LDBC SNB Business Intelligence (rmp #515): the converter of
//! the initial snapshot, the reader of the update batches and the reader of
//! the parameter files.
//!
//! **Source.** `composite-projected-fk` CSV files with quotes and without
//! headers, as the Neo4j implementation of the reference reads them
//! (`ldbc/ldbc_snb_bi` @ `47dd38b`, Apache-2.0): `neo4j/README.md` (layout),
//! `neo4j/headers/{static,dynamic}/*.csv` (columns and types) and
//! `neo4j/scripts/import.sh` (labels, edge types, `--id-type=INTEGER`,
//! `--ignore-empty-strings=true`). A file may be compressed with gzip.
//!
//! **Data model:** the reference's. KNOWS is stored once per pair, a date of
//! a dynamic entity is a `ZONED DATETIME`, a birthday a `DATE`, and an empty
//! text is absent.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::ops::bulk::IdType;
use crate::test_support::datasets::Converter;
use crate::test_support::datasets::prepare::{Dedup, Rows, Table, TableKind};
use crate::types::{Value, ZonedDateTime};
use crate::{Parameters, Session};

use super::{Run, Statements};

/// The type of a column.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty {
    /// `INT64`.
    Int,
    /// A character string.
    Text,
    /// A list of strings, separated by `;`.
    Texts,
    /// `ZONED DATETIME`.
    Datetime,
    /// `DATE`.
    Date,
}

impl Ty {
    /// The type's name in lpg's import header (TS-26).
    fn header(self) -> &'static str {
        match self {
            Ty::Int => "long",
            Ty::Text => "string",
            Ty::Texts => "string[]",
            Ty::Datetime => "datetime",
            Ty::Date => "date",
        }
    }

    /// The value of `text`: an empty text is null.
    fn value(self, text: &str) -> Result<Value, String> {
        if text.is_empty() {
            return Ok(Value::Null);
        }
        Ok(match self {
            Ty::Int => Value::Int(
                text.parse::<i64>()
                    .map_err(|e| format!("integer {text:?}: {e}"))?,
            ),
            Ty::Text => Value::string(text),
            Ty::Texts => Value::List(
                text.split(';')
                    .map(Value::string)
                    .collect::<Vec<_>>()
                    .into(),
            ),
            Ty::Datetime => datetime(text)?,
            Ty::Date => Value::Date(
                text.parse::<jiff::civil::Date>()
                    .map_err(|e| format!("date {text:?}: {e}"))?,
            ),
        })
    }
}

/// The `ZONED DATETIME` in UTC of an ISO 8601 text with an offset.
fn datetime(text: &str) -> Result<Value, String> {
    let ts = text
        .parse::<jiff::Timestamp>()
        .map_err(|e| format!("datetime {text:?}: {e}"))?;
    Ok(Value::ZonedDateTime(Box::new(ZonedDateTime::with_offset(
        ts,
        jiff::tz::Offset::UTC,
    ))))
}

/// A node file: its directory, ID space, labels and columns. A column of
/// name `LABEL` holds one more label, one of `extra`.
struct NodeFile {
    entity: &'static str,
    space: &'static str,
    labels: &'static [&'static str],
    columns: &'static [(&'static str, Ty)],
    extra: &'static [&'static str],
}

/// The column that names a node's second label.
const LABEL: &str = "LABEL";

/// An edge file: its directory (`<start>_<name>_<end>`), edge type, the ID
/// spaces of its start and end, and its property besides `creationDate`.
struct EdgeFile {
    entity: &'static str,
    ty: &'static str,
    start: &'static str,
    end: &'static str,
    /// Whether its first column is `creationDate`: a dynamic entity.
    dynamic: bool,
    prop: Option<&'static str>,
}

const NAMED: &[(&str, Ty)] = &[("id", Ty::Int), ("name", Ty::Text), ("url", Ty::Text)];

const NODE_FILES: &[NodeFile] = &[
    NodeFile {
        entity: "Place",
        space: "Place",
        labels: &["Place"],
        columns: &[
            ("id", Ty::Int),
            ("name", Ty::Text),
            ("url", Ty::Text),
            (LABEL, Ty::Text),
        ],
        extra: &["City", "Country", "Continent"],
    },
    NodeFile {
        entity: "Organisation",
        space: "Organisation",
        labels: &["Organisation"],
        columns: &[
            ("id", Ty::Int),
            (LABEL, Ty::Text),
            ("name", Ty::Text),
            ("url", Ty::Text),
        ],
        extra: &["Company", "University"],
    },
    NodeFile {
        entity: "TagClass",
        space: "TagClass",
        labels: &["TagClass"],
        columns: NAMED,
        extra: &[],
    },
    NodeFile {
        entity: "Tag",
        space: "Tag",
        labels: &["Tag"],
        columns: NAMED,
        extra: &[],
    },
    NodeFile {
        entity: "Comment",
        space: "Comment",
        labels: &["Comment", "Message"],
        columns: &[
            ("creationDate", Ty::Datetime),
            ("id", Ty::Int),
            ("locationIP", Ty::Text),
            ("browserUsed", Ty::Text),
            ("content", Ty::Text),
            ("length", Ty::Int),
        ],
        extra: &[],
    },
    NodeFile {
        entity: "Forum",
        space: "Forum",
        labels: &["Forum"],
        columns: &[
            ("creationDate", Ty::Datetime),
            ("id", Ty::Int),
            ("title", Ty::Text),
        ],
        extra: &[],
    },
    NodeFile {
        entity: "Person",
        space: "Person",
        labels: &["Person"],
        columns: &[
            ("creationDate", Ty::Datetime),
            ("id", Ty::Int),
            ("firstName", Ty::Text),
            ("lastName", Ty::Text),
            ("gender", Ty::Text),
            ("birthday", Ty::Date),
            ("locationIP", Ty::Text),
            ("browserUsed", Ty::Text),
            ("speaks", Ty::Texts),
            ("email", Ty::Texts),
        ],
        extra: &[],
    },
    NodeFile {
        entity: "Post",
        space: "Post",
        labels: &["Post", "Message"],
        columns: &[
            ("creationDate", Ty::Datetime),
            ("id", Ty::Int),
            ("imageFile", Ty::Text),
            ("locationIP", Ty::Text),
            ("browserUsed", Ty::Text),
            ("language", Ty::Text),
            ("content", Ty::Text),
            ("length", Ty::Int),
        ],
        extra: &[],
    },
];

/// An edge file of the static part: no property.
const fn fixed(
    entity: &'static str,
    ty: &'static str,
    start: &'static str,
    end: &'static str,
) -> EdgeFile {
    EdgeFile {
        entity,
        ty,
        start,
        end,
        dynamic: false,
        prop: None,
    }
}

/// An edge file of the dynamic part: `creationDate` and maybe `prop`.
const fn dynamic(
    entity: &'static str,
    ty: &'static str,
    start: &'static str,
    end: &'static str,
    prop: Option<&'static str>,
) -> EdgeFile {
    EdgeFile {
        entity,
        ty,
        start,
        end,
        dynamic: true,
        prop,
    }
}

/// The dynamic edges are in the order in which the reference inserts them
/// (`neo4j/benchmark.py`, `insert_edges`).
#[rustfmt::skip]
const EDGE_FILES: &[EdgeFile] = &[
    fixed("Place_isPartOf_Place", "IS_PART_OF", "Place", "Place"),
    fixed("TagClass_isSubclassOf_TagClass", "IS_SUBCLASS_OF", "TagClass", "TagClass"),
    fixed("Organisation_isLocatedIn_Place", "IS_LOCATED_IN", "Organisation", "Place"),
    fixed("Tag_hasType_TagClass", "HAS_TYPE", "Tag", "TagClass"),
    dynamic("Comment_hasCreator_Person", "HAS_CREATOR", "Comment", "Person", None),
    dynamic("Comment_hasTag_Tag", "HAS_TAG", "Comment", "Tag", None),
    dynamic("Comment_isLocatedIn_Country", "IS_LOCATED_IN", "Comment", "Place", None),
    dynamic("Comment_replyOf_Comment", "REPLY_OF", "Comment", "Comment", None),
    dynamic("Comment_replyOf_Post", "REPLY_OF", "Comment", "Post", None),
    dynamic("Forum_containerOf_Post", "CONTAINER_OF", "Forum", "Post", None),
    dynamic("Forum_hasMember_Person", "HAS_MEMBER", "Forum", "Person", None),
    dynamic("Forum_hasModerator_Person", "HAS_MODERATOR", "Forum", "Person", None),
    dynamic("Forum_hasTag_Tag", "HAS_TAG", "Forum", "Tag", None),
    dynamic("Person_hasInterest_Tag", "HAS_INTEREST", "Person", "Tag", None),
    dynamic("Person_isLocatedIn_City", "IS_LOCATED_IN", "Person", "Place", None),
    dynamic("Person_knows_Person", "KNOWS", "Person", "Person", None),
    dynamic("Person_likes_Comment", "LIKES", "Person", "Comment", None),
    dynamic("Person_likes_Post", "LIKES", "Person", "Post", None),
    dynamic("Person_studyAt_University", "STUDY_AT", "Person", "Organisation", Some("classYear")),
    dynamic("Person_workAt_Company", "WORK_AT", "Person", "Organisation", Some("workFrom")),
    dynamic("Post_hasCreator_Person", "HAS_CREATOR", "Post", "Person", None),
    dynamic("Post_hasTag_Tag", "HAS_TAG", "Post", "Tag", None),
    dynamic("Post_isLocatedIn_Country", "IS_LOCATED_IN", "Post", "Place", None),
];

/// The entities a batch deletes, in the order of the reference
/// (`neo4j/benchmark.py`, `delete_nodes` and `delete_edges`).
const DELETES: &[&str] = &[
    "Comment",
    "Post",
    "Forum",
    "Person",
    "Forum_hasMember_Person",
    "Person_knows_Person",
    "Person_likes_Comment",
    "Person_likes_Post",
];

/// The directory of the initial snapshot in the archive.
const SNAPSHOT: &str = "initial_snapshot";

/// Whether `path` is a CSV file, compressed or not.
fn is_csv(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".csv") || n.ends_with(".csv.gz"))
}

/// The entity of a data file: the name of its directory.
fn entity_of(path: &Path) -> Option<&str> {
    path.parent()?.file_name()?.to_str()
}

/// Whether an extracted file belongs to the initial snapshot: a CSV file of
/// a known entity.
pub(super) fn is_snapshot_file(path: &Path) -> bool {
    is_csv(path)
        && path.components().any(|c| c.as_os_str() == SNAPSHOT)
        && entity_of(path).is_some_and(|e| {
            NODE_FILES.iter().any(|f| f.entity == e) || EDGE_FILES.iter().any(|f| f.entity == e)
        })
}

/// The number of entities of the initial snapshot: each has a directory.
pub(super) fn entities() -> usize {
    NODE_FILES.len() + EDGE_FILES.len()
}

/// The number of entities among `files`.
pub(super) fn entities_of<'a>(files: impl Iterator<Item = &'a Path>) -> usize {
    files
        .filter_map(entity_of)
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

/// The directory that holds `initial_snapshot`, `inserts` and `deletes`,
/// from a file of the initial snapshot.
pub(super) fn data_root(snapshot_file: &Path) -> Option<PathBuf> {
    let dir = snapshot_file
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == SNAPSHOT))?;
    dir.parent().map(Path::to_path_buf)
}

/// Calls `each` with every record of the `|`-delimited file at `path`,
/// decompressed by `gzip -dc` if its name ends in `.gz`.
fn records(
    path: &Path,
    mut each: impl FnMut(&csv::StringRecord) -> Result<(), String>,
) -> Result<(), String> {
    let at = |e: String| format!("{}: {e}", path.display());
    let mut read = |input: Box<dyn Read>| -> Result<(), String> {
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(b'|')
            .has_headers(false)
            .from_reader(input);
        let mut rec = csv::StringRecord::new();
        while reader
            .read_record(&mut rec)
            .map_err(|e| at(e.to_string()))?
        {
            each(&rec).map_err(|e| at(format!("record {}: {e}", reader.position().record())))?;
        }
        Ok(())
    };
    if path.extension().is_none_or(|e| e != "gz") {
        let file = std::fs::File::open(path).map_err(|e| at(e.to_string()))?;
        return read(Box::new(file));
    }
    let mut child = Command::new("gzip")
        .arg("-dc")
        .arg(path)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| at(format!("run gzip: {e}")))?;
    let out = child
        .stdout
        .take()
        .ok_or_else(|| at("gzip stdout".to_owned()))?;
    // The pipe is closed when `read` returns, so `gzip` ends in either case.
    let done = read(Box::new(out));
    let status = child
        .wait()
        .map_err(|e| at(format!("wait for gzip: {e}")))?;
    done?;
    if status.success() {
        Ok(())
    } else {
        Err(at(format!("gzip -dc: {status}")))
    }
}

/// Fails unless `rec` has `width` fields.
fn check_width(rec: &csv::StringRecord, width: usize) -> Result<(), String> {
    if rec.len() == width {
        Ok(())
    } else {
        Err(format!("{} fields, expected {width}", rec.len()))
    }
}

/// The converter of the initial snapshot (module documentation).
pub(super) struct BiConverter;

impl BiConverter {
    fn node_table(f: &NodeFile, extra: Option<&str>) -> String {
        extra.map_or_else(|| f.entity.to_owned(), |x| format!("{}_{x}", f.entity))
    }

    fn index(tables: &[Table], name: &str) -> Result<usize, String> {
        tables
            .iter()
            .position(|t| t.name == name)
            .ok_or_else(|| format!("no table {name}"))
    }

    fn nodes(f: &NodeFile, tables: &[Table], source: &Path, out: &mut Rows) -> Result<(), String> {
        let label = f.columns.iter().position(|(n, _)| *n == LABEL);
        let id = f
            .columns
            .iter()
            .position(|(n, _)| *n == "id")
            .ok_or("no id column")?;
        records(source, |rec| {
            check_width(rec, f.columns.len())?;
            let table = Self::index(tables, &Self::node_table(f, label.map(|i| &rec[i])))?;
            let mut row = vec![rec[id].to_owned()];
            row.extend(
                rec.iter()
                    .enumerate()
                    .filter(|(i, _)| *i != id && Some(*i) != label)
                    .map(|(_, v)| v.to_owned()),
            );
            out.push(table, row);
            Ok(())
        })
    }

    fn edges(f: &EdgeFile, tables: &[Table], source: &Path, out: &mut Rows) -> Result<(), String> {
        let table = Self::index(tables, f.entity)?;
        let first = usize::from(f.dynamic);
        records(source, |rec| {
            check_width(rec, first + 2 + usize::from(f.prop.is_some()))?;
            let mut row = vec![rec[first].to_owned(), rec[first + 1].to_owned()];
            if f.dynamic {
                row.push(rec[0].to_owned());
            }
            if f.prop.is_some() {
                row.push(rec[first + 2].to_owned());
            }
            out.push(table, row);
            Ok(())
        })
    }
}

impl Converter for BiConverter {
    fn id(&self) -> String {
        "ldbc-snb-bi-1".to_owned()
    }

    fn tables(&self) -> Vec<Table> {
        let mut out = Vec::new();
        for f in NODE_FILES {
            let mut header = vec![format!("id:ID({})", f.space)];
            header.extend(
                f.columns
                    .iter()
                    .filter(|(n, _)| *n != "id" && *n != LABEL)
                    .map(|(n, t)| format!("{n}:{}", t.header())),
            );
            let extra: Vec<Option<&str>> = if f.extra.is_empty() {
                vec![None]
            } else {
                f.extra.iter().copied().map(Some).collect()
            };
            for x in extra {
                out.push(Table {
                    name: Self::node_table(f, x),
                    kind: TableKind::Nodes {
                        labels: f
                            .labels
                            .iter()
                            .copied()
                            .chain(x)
                            .map(str::to_owned)
                            .collect(),
                    },
                    header: header.clone(),
                    dedup: Dedup::Key(1),
                });
            }
        }
        for f in EDGE_FILES {
            let mut header = vec![
                format!(":START_ID({})", f.start),
                format!(":END_ID({})", f.end),
            ];
            if f.dynamic {
                header.push("creationDate:datetime".to_owned());
            }
            header.extend(f.prop.map(|p| format!("{p}:long")));
            out.push(Table {
                name: f.entity.to_owned(),
                kind: TableKind::Edges {
                    ty: f.ty.to_owned(),
                },
                header,
                // Every row is an edge, as Neo4j's importer keeps every row.
                dedup: Dedup::None,
            });
        }
        out
    }

    fn id_type(&self) -> IdType {
        IdType::Integer
    }

    fn convert(&self, source: &Path, out: &mut Rows) -> Result<(), String> {
        let entity = entity_of(source).ok_or_else(|| format!("{}: no entity", source.display()))?;
        let tables = self.tables();
        if let Some(f) = NODE_FILES.iter().find(|f| f.entity == entity) {
            Self::nodes(f, &tables, source, out)
        } else if let Some(f) = EDGE_FILES.iter().find(|f| f.entity == entity) {
            Self::edges(f, &tables, source, out)
        } else {
            Err(format!("{}: unknown entity {entity}", source.display()))
        }
    }
}

// ---------------------------------------------------------------------
// Parameters
// ---------------------------------------------------------------------

/// A row of a parameter file.
pub(super) struct ParameterRow {
    /// Its fields as the file has them.
    pub(super) raw: Vec<String>,
    /// The parameters of the query.
    pub(super) params: Parameters,
}

/// The rows of the parameter file of `variant` (`1`, `2a`, …) in `dir`. Its
/// header gives `name:TYPE` per column; the types are read as
/// `cast_parameter_to_driver_input` of the reference reads them
/// (`neo4j/queries.py`), so a `DATE` is a midnight in UTC.
///
/// # Errors
///
/// A message naming the file and the field that cannot be read.
pub(super) fn parameters(dir: &Path, variant: &str) -> Result<Vec<ParameterRow>, String> {
    let path = dir.join(format!("bi-{variant}.csv"));
    let mut header: Vec<(String, String)> = Vec::new();
    let mut out = Vec::new();
    records(&path, |rec| {
        if header.is_empty() {
            for h in rec {
                let (name, ty) = h.split_once(':').ok_or_else(|| format!("header {h:?}"))?;
                header.push((name.to_owned(), ty.to_owned()));
            }
            return Ok(());
        }
        let mut params = Parameters::new();
        for ((name, ty), text) in header.iter().zip(rec) {
            let value = match ty.as_str() {
                "ID" | "INT" | "INT32" | "INT64" => Ty::Int.value(text)?,
                "STRING" => Value::string(text),
                "STRING[]" => Ty::Texts.value(text)?,
                "DATE" => datetime(&format!("{text}T00:00:00+00:00"))?,
                "DATETIME" => datetime(text)?,
                other => return Err(format!("parameter type {other:?}")),
            };
            params.insert(name.clone(), value);
        }
        out.push(ParameterRow {
            raw: rec.iter().map(str::to_owned).collect(),
            params,
        });
        Ok(())
    })?;
    Ok(out)
}

// ---------------------------------------------------------------------
// Batches
// ---------------------------------------------------------------------

/// The rows of one statement of a batch.
const BATCH_ROWS: usize = 1000;

/// The files of `entity` in the batch of `date`, sorted: `kind` is `inserts`
/// or `deletes`. An entity without a directory has no change.
fn batch_files(root: &Path, kind: &str, entity: &str, date: &str) -> Result<Vec<PathBuf>, String> {
    let dir = root
        .join(kind)
        .join("dynamic")
        .join(entity)
        .join(format!("batch_id={date}"));
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let at = |e: std::io::Error| format!("{}: {e}", dir.display());
    let mut files = Vec::new();
    for e in std::fs::read_dir(&dir).map_err(at)? {
        let path = e.map_err(at)?.path();
        if is_csv(&path) {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// The records of the rows of `path`: `columns` names and types its first
/// columns, and a column without a name is left out.
fn batch_rows(path: &Path, columns: &[(&str, Ty)]) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    records(path, |rec| {
        if rec.len() < columns.len() {
            return Err(format!("{} fields, expected {}", rec.len(), columns.len()));
        }
        let mut fields: Vec<(Arc<str>, Value)> = Vec::with_capacity(columns.len());
        for ((name, ty), text) in columns.iter().zip(rec) {
            if !name.is_empty() {
                fields.push((Arc::from(*name), ty.value(text)?));
            }
        }
        out.push(Value::Record(fields.into()));
        Ok(())
    })?;
    Ok(out)
}

/// What a batch changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Applied {
    /// Rows of the insert files.
    pub(super) inserts: u64,
    /// Inserted rows that created no element: an endpoint is not there.
    pub(super) unmatched: u64,
    /// Rows of the delete files.
    pub(super) deletes: u64,
    /// Nodes the deletes removed.
    pub(super) nodes_deleted: u64,
    /// Edges the deletes removed.
    pub(super) edges_deleted: u64,
}

/// Applies the batch of `date` under `root` with the statements `updates`
/// (`updates.tasks`), in the order of the reference: inserted nodes, inserted
/// edges, deleted nodes, deleted edges, each file before the next.
///
/// # Errors
///
/// A file that cannot be read, or the statement that failed.
pub(super) async fn apply_batch(
    s: &Session,
    run: &Run,
    updates: &Statements,
    root: &Path,
    date: &str,
) -> Result<Applied, String> {
    let mut done = Applied::default();
    let nodes = ["Comment", "Forum", "Person", "Post"];
    let edges = EDGE_FILES.iter().filter(|f| f.dynamic).map(|f| f.entity);
    for entity in nodes.into_iter().chain(edges) {
        let columns: Vec<(&str, Ty)> = match NODE_FILES.iter().find(|f| f.entity == entity) {
            Some(f) => f.columns.to_vec(),
            None => {
                let mut c = vec![
                    ("creationDate", Ty::Datetime),
                    ("startId", Ty::Int),
                    ("endId", Ty::Int),
                ];
                let f = EDGE_FILES.iter().find(|f| f.entity == entity);
                c.extend(f.and_then(|f| f.prop).map(|p| (p, Ty::Int)));
                c
            }
        };
        let gql = updates.get(&format!("INS_{entity}"));
        for path in batch_files(root, "inserts", entity, date)? {
            for rows in batch_rows(&path, &columns)?.chunks(BATCH_ROWS) {
                let c = run.write(s, gql, list("rows", rows)).await?;
                let n = rows.len() as u64;
                done.inserts += n;
                done.unmatched += n - (c.nodes_created + c.edges_created).min(n);
            }
        }
    }
    for entity in DELETES {
        let columns: &[(&str, Ty)] = if entity.contains('_') {
            &[("", Ty::Text), ("startId", Ty::Int), ("endId", Ty::Int)]
        } else {
            &[("", Ty::Text), ("id", Ty::Int)]
        };
        let statements = if *entity == "Person" {
            ["DEL_Person_messages", "DEL_Person_forums", "DEL_Person"]
                .map(str::to_owned)
                .to_vec()
        } else {
            vec![format!("DEL_{entity}")]
        };
        for path in batch_files(root, "deletes", entity, date)? {
            let all = batch_rows(&path, columns)?;
            done.deletes += all.len() as u64;
            for rows in all.chunks(BATCH_ROWS) {
                for name in &statements {
                    let c = run.write(s, updates.get(name), list("rows", rows)).await?;
                    done.nodes_deleted += c.nodes_deleted;
                    done.edges_deleted += c.edges_deleted;
                }
            }
        }
    }
    Ok(done)
}

/// One parameter `name` that holds the list `items`.
pub(super) fn list(name: &str, items: &[Value]) -> Parameters {
    Parameters::from([(name.to_owned(), Value::List(items.into()))])
}
