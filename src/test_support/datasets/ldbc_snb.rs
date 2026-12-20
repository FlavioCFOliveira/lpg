//! The LDBC SNB Interactive v1 pieces of the dataset suite (rmp #110;
//! TS-30 Datasets): the converter of the composite CSV files, the catalogue
//! of the 29 operation types and their GQL translations, the reader of the
//! validation file and the replay that compares lpg's results with it.
//!
//! **Source.** `social_network-sf<scale>-CsvComposite-LongDateFormatter`
//! (LDBC datagen, `|` delimiter, `;` multi-values, epoch milliseconds),
//! loaded as R-LDBCI loads it into Neo4j: `ldbc/ldbc_snb_interactive_v1_impls`
//! @ `11db98c` (Apache-2.0), `cypher/scripts/headers.txt`,
//! `cypher/scripts/convert-csvs.sh` and `cypher/scripts/import-to-neo4j.sh`:
//! `--id-type=INTEGER`, one ID space per entity, `Comment:Message` and
//! `Post:Message`, the place and organisation types as labels (`City`,
//! `Country`, `Continent`, `Company`, `University`), `language` loaded as
//! `speaks`.
//!
//! **One change of data model** (rmp #110 DECISION, data model): KNOWS is
//! stored in both directions, as R-LDBCI's PostgreSQL implementation stores
//! it (`postgres/ddl/load.sql:23-24`, `postgres/queries/interactive-update-8.sql`),
//! chosen when lpg's GQL had no undirected edge pattern (G043, supported
//! since rmp #199). Every query of the workload reads KNOWS without
//! direction; the translations read it as `-[:KNOWS]->`, which matches each
//! friendship once per direction, as Neo4j's undirected pattern matches its
//! one KNOWS edge once per direction.
//!
//! **Archives.** The converter runs one job per CSV file
//! ([`super::prepare`]), so a `.tar.zst` archive is first extracted once into
//! the cache ([`extract_tar_zst`]); the extraction is reused while the
//! archive's checksum is the same.
//!
//! **Replay** ([`replay`]): the validation file holds one operation per line,
//! `<operation JSON>|<expected result JSON>` (driver
//! `ldbc/ldbc_snb_interactive_v1_driver` @ `v1.2.0`, Apache-2.0,
//! `validation/ValidationParamsToCsvRows.java`); the operation type is
//! deduced from its JSON keys, as the driver's Jackson `DEDUCTION` typing
//! does (`Operation.java:54`). Updates run in file order, each in its own
//! transaction, as the driver's validate mode runs them (R-LDBCI
//! `README.md` "Driver modes"); the reads between two updates depend on no
//! other read, so they run on several sessions at once, each against the
//! graph every earlier update left, which is what a serial replay sees.
//! Each read is compared with its expected result under the driver's
//! equality of that result type. The mismatch of the smallest line stops
//! the replay with its line, operation, expected and actual rows; the
//! framework adds the reproduce line (Lucene `CheckHits.checkEqual`
//! fails at the first differing hit, `tests/search/CheckHits.java:222-245` @
//! `3d903e3`; Turso's `sqltest` compares each statement's rows exactly,
//! `testing/sqltest/src/comparison/exact.rs:6-33` @ `1ce6968`).
//!
//! The GQL texts live in `src/suites/ldbc_snb/` (one file per operation
//! type, and one per element statement of an update; each starts with a
//! `/* … */` comment naming its source, licence and status), outside every
//! directory named `datasets`, which the repository guard reserves
//! (`.config/datasets.sh guard`).

use std::collections::{BTreeMap, HashSet};
use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde_json::Value as J;

use super::catalogue::DatasetFile;
use super::prepare::{Converter, Dedup, Rows, Source, Table, TableKind};
use crate::ops::bulk::IdType;
use crate::types::Value;
use crate::{Error, Isolation, Parameters, ResultStream, Session, Transaction, TransactionOptions};

// ---------------------------------------------------------------------
// Archives
// ---------------------------------------------------------------------

/// A file or directory name made of `text`: anything but ASCII letters,
/// digits, `_`, `-` and `.` replaced by `-`.
fn safe(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_-.".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Extracts the `.tar.zst` archive `file` once into
/// `<cache>/prepared/extract/<checksum>/` (`zstd -dc | tar -x`, after the
/// archive is checked against its catalogue checksum) and returns, sorted by
/// path, a [`Source`] for each extracted file that `keep` accepts, keyed by
/// the archive's checksum and the file's path in the archive. The directory
/// is filled under a temporary name and renamed into place, so a reader never
/// sees a partial extraction (the pattern of [`super::prepare`]).
///
/// # Errors
///
/// A message naming the archive and the step that failed.
pub(crate) fn extract_tar_zst(
    cache: &Path,
    file: &DatasetFile,
    keep: impl Fn(&Path) -> bool,
) -> Result<Vec<Source>, String> {
    let checksum = file.entry.checksum.to_string();
    let dir = cache.join("prepared").join("extract").join(safe(&checksum));
    if !dir.is_dir() {
        file.entry.checksum.verify(&file.path)?;
        let parent = dir.parent().expect("a parent directory");
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        let tmp = parent.join(format!(".{}.tmp-{}", safe(&checksum), std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        let r = untar(&file.path, &tmp);
        if let Err(e) = r {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, &dir) {
            let _ = std::fs::remove_dir_all(&tmp);
            // Another process completed it first.
            if !dir.is_dir() {
                return Err(format!("rename into {}: {e}", dir.display()));
            }
        }
    }
    let mut paths = Vec::new();
    walk(&dir, &mut paths)?;
    paths.sort();
    Ok(paths
        .into_iter()
        .filter(|p| {
            let hidden = p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'));
            !hidden && keep(p)
        })
        .map(|p| {
            let rel = p
                .strip_prefix(&dir)
                .unwrap_or(&p)
                .to_string_lossy()
                .into_owned();
            Source {
                key: format!("{checksum}/{rel}"),
                path: p,
                checksum: None,
            }
        })
        .collect())
}

/// `zstd -dc <archive> | tar -x -C <dir>`.
fn untar(archive: &Path, dir: &Path) -> Result<(), String> {
    let mut zstd = Command::new("zstd")
        .args(["-dcq"])
        .arg(archive)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("run zstd: {e}"))?;
    let out = zstd.stdout.take().ok_or("zstd stdout")?;
    let tar = Command::new("tar")
        .arg("-x")
        .arg("-C")
        .arg(dir)
        .stdin(out)
        .status()
        .map_err(|e| format!("run tar: {e}"))?;
    let z = zstd.wait().map_err(|e| format!("wait for zstd: {e}"))?;
    if !z.success() || !tar.success() {
        return Err(format!(
            "zstd -dc {} | tar -x failed: zstd {z}, tar {tar}",
            archive.display()
        ));
    }
    Ok(())
}

/// Every regular file under `dir`, recursively.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
    for e in entries {
        let e = e.map_err(|err| format!("read {}: {err}", dir.display()))?;
        let t = e
            .file_type()
            .map_err(|err| format!("stat {}: {err}", e.path().display()))?;
        if t.is_dir() {
            walk(&e.path(), out)?;
        } else if t.is_file() {
            out.push(e.path());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------
// Converter
// ---------------------------------------------------------------------

/// An LDBC node file: its stem (the file name without `_<n>_<n>.csv`), its
/// ID space, the labels of its nodes, its source header after `id` with the
/// lpg header field of each column (`None`: the column chooses the extra
/// label, below), and the extra label per value of that column, if any.
struct NodeFile {
    stem: &'static str,
    space: &'static str,
    labels: &'static [&'static str],
    columns: &'static [(&'static str, Option<&'static str>)],
    by_type: &'static [(&'static str, &'static str)],
}

/// An LDBC edge file: its stem, edge type, the ID spaces of its start and
/// end, and its property column (source name, lpg header field), if any.
struct EdgeFile {
    stem: &'static str,
    ty: &'static str,
    start: &'static str,
    end: &'static str,
    prop: Option<(&'static str, &'static str)>,
}

/// R-LDBCI `cypher/scripts/headers.txt`, `convert-csvs.sh` and
/// `import-to-neo4j.sh:32-41` (labels), measured against the SF0.1 headers
/// on 2026-12-12.
const NODE_FILES: &[NodeFile] = &[
    NodeFile {
        stem: "place",
        space: "Place",
        labels: &["Place"],
        columns: &[
            ("name", Some("name:string")),
            ("url", Some("url:string")),
            ("type", None),
        ],
        by_type: &[
            ("city", "City"),
            ("country", "Country"),
            ("continent", "Continent"),
        ],
    },
    NodeFile {
        stem: "organisation",
        space: "Organisation",
        labels: &["Organisation"],
        columns: &[
            ("type", None),
            ("name", Some("name:string")),
            ("url", Some("url:string")),
        ],
        by_type: &[("company", "Company"), ("university", "University")],
    },
    NodeFile {
        stem: "tagclass",
        space: "TagClass",
        labels: &["TagClass"],
        columns: &[("name", Some("name:string")), ("url", Some("url:string"))],
        by_type: &[],
    },
    NodeFile {
        stem: "tag",
        space: "Tag",
        labels: &["Tag"],
        columns: &[("name", Some("name:string")), ("url", Some("url:string"))],
        by_type: &[],
    },
    NodeFile {
        stem: "comment",
        space: "Comment",
        labels: &["Comment", "Message"],
        columns: &[
            ("creationDate", Some("creationDate:long")),
            ("locationIP", Some("locationIP:string")),
            ("browserUsed", Some("browserUsed:string")),
            ("content", Some("content:string")),
            ("length", Some("length:long")),
        ],
        by_type: &[],
    },
    NodeFile {
        stem: "forum",
        space: "Forum",
        labels: &["Forum"],
        columns: &[
            ("title", Some("title:string")),
            ("creationDate", Some("creationDate:long")),
        ],
        by_type: &[],
    },
    NodeFile {
        stem: "person",
        space: "Person",
        labels: &["Person"],
        columns: &[
            ("firstName", Some("firstName:string")),
            ("lastName", Some("lastName:string")),
            ("gender", Some("gender:string")),
            ("birthday", Some("birthday:long")),
            ("creationDate", Some("creationDate:long")),
            ("locationIP", Some("locationIP:string")),
            ("browserUsed", Some("browserUsed:string")),
            ("language", Some("speaks:string[]")),
            ("email", Some("email:string[]")),
        ],
        by_type: &[],
    },
    NodeFile {
        stem: "post",
        space: "Post",
        labels: &["Post", "Message"],
        columns: &[
            ("imageFile", Some("imageFile:string")),
            ("creationDate", Some("creationDate:long")),
            ("locationIP", Some("locationIP:string")),
            ("browserUsed", Some("browserUsed:string")),
            ("language", Some("language:string")),
            ("content", Some("content:string")),
            ("length", Some("length:long")),
        ],
        by_type: &[],
    },
];

/// R-LDBCI `cypher/scripts/headers.txt` and `import-to-neo4j.sh:42-64`.
const EDGE_FILES: &[EdgeFile] = &[
    EdgeFile {
        stem: "place_isPartOf_place",
        ty: "IS_PART_OF",
        start: "Place",
        end: "Place",
        prop: None,
    },
    EdgeFile {
        stem: "tagclass_isSubclassOf_tagclass",
        ty: "IS_SUBCLASS_OF",
        start: "TagClass",
        end: "TagClass",
        prop: None,
    },
    EdgeFile {
        stem: "organisation_isLocatedIn_place",
        ty: "IS_LOCATED_IN",
        start: "Organisation",
        end: "Place",
        prop: None,
    },
    EdgeFile {
        stem: "tag_hasType_tagclass",
        ty: "HAS_TYPE",
        start: "Tag",
        end: "TagClass",
        prop: None,
    },
    EdgeFile {
        stem: "comment_hasCreator_person",
        ty: "HAS_CREATOR",
        start: "Comment",
        end: "Person",
        prop: None,
    },
    EdgeFile {
        stem: "comment_isLocatedIn_place",
        ty: "IS_LOCATED_IN",
        start: "Comment",
        end: "Place",
        prop: None,
    },
    EdgeFile {
        stem: "comment_replyOf_comment",
        ty: "REPLY_OF",
        start: "Comment",
        end: "Comment",
        prop: None,
    },
    EdgeFile {
        stem: "comment_replyOf_post",
        ty: "REPLY_OF",
        start: "Comment",
        end: "Post",
        prop: None,
    },
    EdgeFile {
        stem: "forum_containerOf_post",
        ty: "CONTAINER_OF",
        start: "Forum",
        end: "Post",
        prop: None,
    },
    EdgeFile {
        stem: "forum_hasMember_person",
        ty: "HAS_MEMBER",
        start: "Forum",
        end: "Person",
        prop: Some(("joinDate", "joinDate:long")),
    },
    EdgeFile {
        stem: "forum_hasModerator_person",
        ty: "HAS_MODERATOR",
        start: "Forum",
        end: "Person",
        prop: None,
    },
    EdgeFile {
        stem: "forum_hasTag_tag",
        ty: "HAS_TAG",
        start: "Forum",
        end: "Tag",
        prop: None,
    },
    EdgeFile {
        stem: "person_hasInterest_tag",
        ty: "HAS_INTEREST",
        start: "Person",
        end: "Tag",
        prop: None,
    },
    EdgeFile {
        stem: "person_isLocatedIn_place",
        ty: "IS_LOCATED_IN",
        start: "Person",
        end: "Place",
        prop: None,
    },
    EdgeFile {
        stem: "person_knows_person",
        ty: "KNOWS",
        start: "Person",
        end: "Person",
        prop: Some(("creationDate", "creationDate:long")),
    },
    EdgeFile {
        stem: "person_likes_comment",
        ty: "LIKES",
        start: "Person",
        end: "Comment",
        prop: Some(("creationDate", "creationDate:long")),
    },
    EdgeFile {
        stem: "person_likes_post",
        ty: "LIKES",
        start: "Person",
        end: "Post",
        prop: Some(("creationDate", "creationDate:long")),
    },
    EdgeFile {
        stem: "post_hasCreator_person",
        ty: "HAS_CREATOR",
        start: "Post",
        end: "Person",
        prop: None,
    },
    EdgeFile {
        stem: "comment_hasTag_tag",
        ty: "HAS_TAG",
        start: "Comment",
        end: "Tag",
        prop: None,
    },
    EdgeFile {
        stem: "post_hasTag_tag",
        ty: "HAS_TAG",
        start: "Post",
        end: "Tag",
        prop: None,
    },
    EdgeFile {
        stem: "post_isLocatedIn_place",
        ty: "IS_LOCATED_IN",
        start: "Post",
        end: "Place",
        prop: None,
    },
    EdgeFile {
        stem: "person_studyAt_organisation",
        ty: "STUDY_AT",
        start: "Person",
        end: "Organisation",
        prop: Some(("classYear", "classYear:long")),
    },
    EdgeFile {
        stem: "person_workAt_organisation",
        ty: "WORK_AT",
        start: "Person",
        end: "Organisation",
        prop: Some(("workFrom", "workFrom:long")),
    },
];

/// The edge type stored in both directions (module documentation).
const RECIPROCAL: &str = "person_knows_person";

/// The stem of an LDBC CSV file name: `person_knows_person_0_0.csv` →
/// `person_knows_person`; `None` for a name that is not `<stem>_<n>_<n>.csv`.
#[must_use]
pub(crate) fn stem_of(file_name: &str) -> Option<&str> {
    let base = file_name.strip_suffix(".csv")?;
    let (rest, b) = base.rsplit_once('_')?;
    let (stem, a) = rest.rsplit_once('_')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    (digits(a) && digits(b) && !stem.is_empty()).then_some(stem)
}

/// Whether an extracted file of the archive is a graph file the converter
/// reads: a `<stem>_<n>_<n>.csv` of a known stem (the update streams and the
/// `.crc` files are not).
#[must_use]
pub(crate) fn is_graph_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(stem_of)
        .is_some_and(|s| {
            NODE_FILES.iter().any(|f| f.stem == s) || EDGE_FILES.iter().any(|f| f.stem == s)
        })
}

/// An array field of the source (`a;b;c`) as an lpg array field: the same
/// elements, `;`-separated, with `\` escaped (TS-26: inside an array field
/// `\` escapes `;` and `\`; a source element holds no `;`).
fn array_field(text: &str) -> String {
    text.split(';')
        .map(|e| e.replace('\\', "\\\\"))
        .collect::<Vec<_>>()
        .join(";")
}

/// The converter of the composite CSV files (module documentation).
pub(crate) struct SnbConverter;

impl SnbConverter {
    /// The table name of a node file, or of one of its types.
    fn node_table(f: &NodeFile, ty: Option<&str>) -> String {
        match ty {
            Some(t) => format!("{}_{t}", f.stem),
            None => f.stem.to_owned(),
        }
    }

    fn index(tables: &[Table], name: &str) -> usize {
        tables
            .iter()
            .position(|t| t.name == name)
            .unwrap_or_else(|| panic!("no table {name}"))
    }

    fn convert_nodes(
        f: &NodeFile,
        tables: &[Table],
        header: &[String],
        reader: &mut csv::Reader<std::fs::File>,
        out: &mut Rows,
    ) -> Result<(), String> {
        let mut want = vec!["id".to_owned()];
        want.extend(f.columns.iter().map(|(c, _)| (*c).to_owned()));
        if header != want.as_slice() {
            return Err(format!("{}: header {header:?}, expected {want:?}", f.stem));
        }
        let type_col = f
            .columns
            .iter()
            .position(|(_, h)| h.is_none())
            .map(|i| i + 1);
        let single = type_col.is_none().then(|| Self::index(tables, f.stem));
        let typed: Vec<(&str, usize)> = f
            .by_type
            .iter()
            .map(|(v, _)| (*v, Self::index(tables, &Self::node_table(f, Some(v)))))
            .collect();
        for (n, rec) in reader.records().enumerate() {
            let rec = rec.map_err(|e| format!("{} record {}: {e}", f.stem, n + 1))?;
            let mut row = vec![rec[0].to_owned()];
            for (i, (_, h)) in f.columns.iter().enumerate() {
                let Some(h) = h else { continue };
                let v = &rec[i + 1];
                row.push(if h.ends_with("[]") {
                    array_field(v)
                } else {
                    v.to_owned()
                });
            }
            let table = match (single, type_col) {
                (Some(t), _) => t,
                (None, Some(c)) => typed
                    .iter()
                    .find(|(v, _)| *v == &rec[c])
                    .map(|(_, t)| *t)
                    .ok_or_else(|| {
                        format!("{} record {}: unknown type {:?}", f.stem, n + 1, &rec[c])
                    })?,
                (None, None) => unreachable!("a node file has a table"),
            };
            out.push(table, row);
        }
        Ok(())
    }

    fn convert_edges(
        f: &EdgeFile,
        table: usize,
        header: &[String],
        reader: &mut csv::Reader<std::fs::File>,
        out: &mut Rows,
    ) -> Result<(), String> {
        let mut want = vec![format!("{}.id", f.start), format!("{}.id", f.end)];
        if let Some((c, _)) = f.prop {
            want.push(c.to_owned());
        }
        if header != want.as_slice() {
            return Err(format!("{}: header {header:?}, expected {want:?}", f.stem));
        }
        let reciprocal = f.stem == RECIPROCAL;
        let mut pairs: HashSet<(String, String)> = HashSet::new();
        for (n, rec) in reader.records().enumerate() {
            let rec = rec.map_err(|e| format!("{} record {}: {e}", f.stem, n + 1))?;
            let row: Vec<String> = rec.iter().map(str::to_owned).collect();
            if reciprocal {
                // Each friendship is one pair in the source; storing both
                // directions doubles a pair given twice, so refuse that.
                let key = if row[0] <= row[1] {
                    (row[0].clone(), row[1].clone())
                } else {
                    (row[1].clone(), row[0].clone())
                };
                if !pairs.insert(key) {
                    return Err(format!(
                        "{} record {}: the pair {} {} is given twice",
                        f.stem,
                        n + 1,
                        row[0],
                        row[1]
                    ));
                }
                let mut back = row.clone();
                back.swap(0, 1);
                out.push(table, row);
                out.push(table, back);
            } else {
                out.push(table, row);
            }
        }
        Ok(())
    }
}

impl Converter for SnbConverter {
    fn id(&self) -> String {
        "ldbc-snb-interactive-v1.1".to_owned()
    }

    fn tables(&self) -> Vec<Table> {
        let mut out = Vec::new();
        for f in NODE_FILES {
            let mut header = vec![format!("id:ID({})", f.space)];
            header.extend(f.columns.iter().filter_map(|(_, h)| h.map(str::to_owned)));
            let labels = |extra: Option<&str>| {
                let mut l: Vec<String> = f.labels.iter().map(|s| (*s).to_owned()).collect();
                l.extend(extra.map(str::to_owned));
                l
            };
            if f.by_type.is_empty() {
                out.push(Table {
                    name: Self::node_table(f, None),
                    kind: TableKind::Nodes {
                        labels: labels(None),
                    },
                    header: header.clone(),
                    dedup: Dedup::Key(1),
                });
            } else {
                for (v, label) in f.by_type {
                    out.push(Table {
                        name: Self::node_table(f, Some(v)),
                        kind: TableKind::Nodes {
                            labels: labels(Some(label)),
                        },
                        header: header.clone(),
                        dedup: Dedup::Key(1),
                    });
                }
            }
        }
        for f in EDGE_FILES {
            let mut header = vec![
                format!(":START_ID({})", f.start),
                format!(":END_ID({})", f.end),
            ];
            header.extend(f.prop.map(|(_, h)| h.to_owned()));
            out.push(Table {
                name: f.stem.to_owned(),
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
        let name = source
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("{}: not a file name", source.display()))?;
        let stem = stem_of(name).ok_or_else(|| format!("{name}: not an LDBC CSV file name"))?;
        // The datagen writes no quotes: a `"` is part of the text.
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(b'|')
            .quoting(false)
            .has_headers(true)
            .flexible(false)
            .from_path(source)
            .map_err(|e| format!("open {}: {e}", source.display()))?;
        let header: Vec<String> = reader
            .headers()
            .map_err(|e| format!("{name}: header: {e}"))?
            .iter()
            .map(str::to_owned)
            .collect();
        let tables = self.tables();
        if let Some(f) = NODE_FILES.iter().find(|f| f.stem == stem) {
            Self::convert_nodes(f, &tables, &header, &mut reader, out)
        } else if let Some(f) = EDGE_FILES.iter().find(|f| f.stem == stem) {
            Self::convert_edges(f, Self::index(&tables, f.stem), &header, &mut reader, out)
        } else {
            Err(format!("{name}: no table for the stem {stem}"))
        }
    }
}

// ---------------------------------------------------------------------
// Operation types and their GQL
// ---------------------------------------------------------------------

/// An operation type of the workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum OpType {
    /// Interactive complex read 1 to 14.
    Complex(u8),
    /// Interactive short read 1 to 7.
    Short(u8),
    /// Interactive update 1 to 8.
    Update(u8),
}

impl OpType {
    /// Every type, in the order of the coverage table.
    #[must_use]
    pub(crate) fn all() -> Vec<OpType> {
        let mut v: Vec<OpType> = (1..=14).map(OpType::Complex).collect();
        v.extend((1..=7).map(OpType::Short));
        v.extend((1..=8).map(OpType::Update));
        v
    }

    /// R-LDBCI's file stem: `interactive-complex-1`.
    #[must_use]
    pub(crate) fn name(self) -> String {
        match self {
            OpType::Complex(n) => format!("interactive-complex-{n}"),
            OpType::Short(n) => format!("interactive-short-{n}"),
            OpType::Update(n) => format!("interactive-update-{n}"),
        }
    }

    /// The specification's code: `IC1`, `IS1`, `IU1`.
    #[must_use]
    pub(crate) fn code(self) -> String {
        match self {
            OpType::Complex(n) => format!("IC{n}"),
            OpType::Short(n) => format!("IS{n}"),
            OpType::Update(n) => format!("IU{n}"),
        }
    }
}

/// The GQL files of `src/suites/ldbc_snb/`, by stem.
const GQL: &[(&str, &str)] = &[
    (
        "interactive-complex-1",
        include_str!("../../suites/ldbc_snb/interactive-complex-1.gql"),
    ),
    (
        "interactive-complex-2",
        include_str!("../../suites/ldbc_snb/interactive-complex-2.gql"),
    ),
    (
        "interactive-complex-3",
        include_str!("../../suites/ldbc_snb/interactive-complex-3.gql"),
    ),
    (
        "interactive-complex-4",
        include_str!("../../suites/ldbc_snb/interactive-complex-4.gql"),
    ),
    (
        "interactive-complex-5",
        include_str!("../../suites/ldbc_snb/interactive-complex-5.gql"),
    ),
    (
        "interactive-complex-6",
        include_str!("../../suites/ldbc_snb/interactive-complex-6.gql"),
    ),
    (
        "interactive-complex-7",
        include_str!("../../suites/ldbc_snb/interactive-complex-7.gql"),
    ),
    (
        "interactive-complex-8",
        include_str!("../../suites/ldbc_snb/interactive-complex-8.gql"),
    ),
    (
        "interactive-complex-9",
        include_str!("../../suites/ldbc_snb/interactive-complex-9.gql"),
    ),
    (
        "interactive-complex-10",
        include_str!("../../suites/ldbc_snb/interactive-complex-10.gql"),
    ),
    (
        "interactive-complex-11",
        include_str!("../../suites/ldbc_snb/interactive-complex-11.gql"),
    ),
    (
        "interactive-complex-12",
        include_str!("../../suites/ldbc_snb/interactive-complex-12.gql"),
    ),
    (
        "interactive-complex-13",
        include_str!("../../suites/ldbc_snb/interactive-complex-13.gql"),
    ),
    (
        "interactive-complex-14",
        include_str!("../../suites/ldbc_snb/interactive-complex-14.gql"),
    ),
    (
        "interactive-short-1",
        include_str!("../../suites/ldbc_snb/interactive-short-1.gql"),
    ),
    (
        "interactive-short-2",
        include_str!("../../suites/ldbc_snb/interactive-short-2.gql"),
    ),
    (
        "interactive-short-3",
        include_str!("../../suites/ldbc_snb/interactive-short-3.gql"),
    ),
    (
        "interactive-short-4",
        include_str!("../../suites/ldbc_snb/interactive-short-4.gql"),
    ),
    (
        "interactive-short-5",
        include_str!("../../suites/ldbc_snb/interactive-short-5.gql"),
    ),
    (
        "interactive-short-6",
        include_str!("../../suites/ldbc_snb/interactive-short-6.gql"),
    ),
    (
        "interactive-short-7",
        include_str!("../../suites/ldbc_snb/interactive-short-7.gql"),
    ),
    (
        "interactive-update-1",
        include_str!("../../suites/ldbc_snb/interactive-update-1.gql"),
    ),
    (
        "interactive-update-1-add-person-tags",
        include_str!("../../suites/ldbc_snb/interactive-update-1-add-person-tags.gql"),
    ),
    (
        "interactive-update-1-add-person-universities",
        include_str!("../../suites/ldbc_snb/interactive-update-1-add-person-universities.gql"),
    ),
    (
        "interactive-update-1-add-person-companies",
        include_str!("../../suites/ldbc_snb/interactive-update-1-add-person-companies.gql"),
    ),
    (
        "interactive-update-2",
        include_str!("../../suites/ldbc_snb/interactive-update-2.gql"),
    ),
    (
        "interactive-update-3",
        include_str!("../../suites/ldbc_snb/interactive-update-3.gql"),
    ),
    (
        "interactive-update-4",
        include_str!("../../suites/ldbc_snb/interactive-update-4.gql"),
    ),
    (
        "interactive-update-4-add-forum-tags",
        include_str!("../../suites/ldbc_snb/interactive-update-4-add-forum-tags.gql"),
    ),
    (
        "interactive-update-5",
        include_str!("../../suites/ldbc_snb/interactive-update-5.gql"),
    ),
    (
        "interactive-update-6",
        include_str!("../../suites/ldbc_snb/interactive-update-6.gql"),
    ),
    (
        "interactive-update-6-add-post-tags",
        include_str!("../../suites/ldbc_snb/interactive-update-6-add-post-tags.gql"),
    ),
    (
        "interactive-update-7",
        include_str!("../../suites/ldbc_snb/interactive-update-7.gql"),
    ),
    (
        "interactive-update-7-add-comment-tags",
        include_str!("../../suites/ldbc_snb/interactive-update-7-add-comment-tags.gql"),
    ),
    (
        "interactive-update-8",
        include_str!("../../suites/ldbc_snb/interactive-update-8.gql"),
    ),
];

/// The text of GQL file `stem`.
///
/// # Panics
///
/// If there is no such file.
#[must_use]
pub(crate) fn gql(stem: &str) -> &'static str {
    GQL.iter()
        .find(|(s, _)| *s == stem)
        .map(|(_, t)| *t)
        .unwrap_or_else(|| panic!("no GQL file {stem}"))
}

/// The coverage status of an operation type, from the ` * STATUS:` line of
/// the leading `/* … */` comment of its GQL file (rmp #110 DECISION,
/// coverage). The files use bracketed comments: lpg does not support
/// double solidus comments (GB03), measured by binding them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    /// The whole operation is GQL that lpg supports, its final `LIMIT n`
    /// included (GQ13, rmp #164). Every type since rmp #206.
    Translated,
    /// Not expressible in lpg's supported GQL; the file names the missing
    /// features.
    NotExpressible,
}

/// The status of `ty`.
///
/// # Panics
///
/// If its file has no valid ` * STATUS:` line.
#[must_use]
pub(crate) fn status(ty: OpType) -> Status {
    let text = gql(&ty.name());
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix(" * STATUS: "))
        .unwrap_or_else(|| panic!("{}: no STATUS line", ty.name()));
    match line.trim() {
        "translated" => Status::Translated,
        "not-expressible" => Status::NotExpressible,
        s => panic!("{}: unknown STATUS {s:?}", ty.name()),
    }
}

/// The operation type of an operation's JSON object, from its keys, as the
/// driver's Jackson `DEDUCTION` typing finds it (driver `Operation.java:54`;
/// keys from the `@JsonProperty` names of driver v1.2.0
/// `workloads/interactive/Ldbc*.java`).
///
/// # Errors
///
/// A message naming the keys, when no type has them.
pub(crate) fn deduce(op: &serde_json::Map<String, J>) -> Result<OpType, String> {
    let has = |k: &str| op.contains_key(k);
    for n in 1..=12u8 {
        if has(&format!("personIdQ{n}")) {
            return Ok(OpType::Complex(n));
        }
    }
    if has("person1IdQ13StartNode") {
        return Ok(OpType::Complex(13));
    }
    if has("person1IdQ14StartNode") {
        return Ok(OpType::Complex(14));
    }
    for (n, key) in [
        (1u8, "personIdSQ1"),
        (2, "personIdSQ2"),
        (3, "personIdSQ3"),
        (4, "messageIdContent"),
        (5, "messageIdCreator"),
        (6, "messageForumId"),
        (7, "messageRepliesId"),
    ] {
        if has(key) {
            return Ok(OpType::Short(n));
        }
    }
    let ty = if has("personFirstName") {
        1
    } else if has("moderatorPersonId") {
        4
    } else if has("joinDate") {
        5
    } else if has("replyToPostId") {
        7
    } else if has("imageFile") {
        6
    } else if has("person1Id") {
        8
    } else if has("postId") {
        2
    } else if has("commentId") {
        3
    } else {
        let keys: Vec<&String> = op.keys().collect();
        return Err(format!("no operation type has the keys {keys:?}"));
    };
    Ok(OpType::Update(ty))
}

/// A JSON value as an lpg value: integers as `INT64`, other numbers as
/// `FLOAT64`, arrays as lists, objects as records.
#[must_use]
pub(crate) fn value_of(j: &J) -> Value {
    match j {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => n
            .as_i64()
            .map_or_else(|| Value::Float(n.as_f64().unwrap_or(f64::NAN)), Value::Int),
        J::String(s) => Value::String(Arc::from(s.as_str())),
        J::Array(a) => Value::List(a.iter().map(value_of).collect::<Vec<_>>().into()),
        J::Object(o) => Value::Record(
            o.iter()
                .map(|(k, v)| (Arc::from(k.as_str()), value_of(v)))
                .collect::<Vec<_>>()
                .into(),
        ),
    }
}

/// The value of the first of `keys` that `op` has.
fn field<'a>(op: &'a serde_json::Map<String, J>, keys: &[&str]) -> Result<&'a J, String> {
    keys.iter()
        .find_map(|k| op.get(*k))
        .ok_or_else(|| format!("the operation has none of the keys {keys:?}"))
}

/// The milliseconds in a day: R-LDBCI adds days in GMT
/// (`CypherQueryStore.java` `addDays`), which has no daylight saving.
const DAY_MS: i64 = 86_400_000;

/// The parameters of the main statement of `ty` from its JSON object: the
/// driver's keys renamed to the GQL parameters, as R-LDBCI's
/// `CypherQueryStore.java` and `CypherDb.java` map them (dates are epoch
/// milliseconds; IC3 and IC4 get `endDate` = `startDate` + `durationDays`).
///
/// # Errors
///
/// A message naming the missing key.
pub(crate) fn params_of(ty: OpType, op: &serde_json::Map<String, J>) -> Result<Parameters, String> {
    // (GQL parameter, JSON keys in order of preference).
    let map: &[(&str, &[&str])] = match ty {
        OpType::Complex(1) => &[("personId", &["personIdQ1"]), ("firstName", &["firstName"])],
        OpType::Complex(2) => &[("personId", &["personIdQ2"]), ("maxDate", &["maxDate"])],
        OpType::Complex(3) => &[
            ("personId", &["personIdQ3"]),
            ("countryXName", &["countryXName"]),
            ("countryYName", &["countryYName"]),
            ("startDate", &["startDate"]),
        ],
        OpType::Complex(4) => &[("personId", &["personIdQ4"]), ("startDate", &["startDate"])],
        OpType::Complex(5) => &[("personId", &["personIdQ5"]), ("minDate", &["minDate"])],
        OpType::Complex(6) => &[("personId", &["personIdQ6"]), ("tagName", &["tagName"])],
        OpType::Complex(7) => &[("personId", &["personIdQ7"])],
        OpType::Complex(8) => &[("personId", &["personIdQ8"])],
        OpType::Complex(9) => &[("personId", &["personIdQ9"]), ("maxDate", &["maxDate"])],
        OpType::Complex(10) => &[("personId", &["personIdQ10"]), ("month", &["month"])],
        OpType::Complex(11) => &[
            ("personId", &["personIdQ11"]),
            ("countryName", &["countryName"]),
            ("workFromYear", &["workFromYear"]),
        ],
        OpType::Complex(12) => &[
            ("personId", &["personIdQ12"]),
            ("tagClassName", &["tagClassName"]),
        ],
        OpType::Complex(13) => &[
            ("person1Id", &["person1IdQ13StartNode"]),
            ("person2Id", &["person2IdQ13EndNode"]),
        ],
        OpType::Complex(14) => &[
            ("person1Id", &["person1IdQ14StartNode"]),
            ("person2Id", &["person2IdQ14EndNode"]),
        ],
        OpType::Short(1) => &[("personId", &["personIdSQ1"])],
        OpType::Short(2) => &[("personId", &["personIdSQ2"])],
        OpType::Short(3) => &[("personId", &["personIdSQ3"])],
        OpType::Short(4) => &[("messageId", &["messageIdContent"])],
        OpType::Short(5) => &[("messageId", &["messageIdCreator"])],
        OpType::Short(6) => &[("messageId", &["messageForumId"])],
        OpType::Short(7) => &[("messageId", &["messageRepliesId"])],
        OpType::Update(1) => &[
            ("personId", &["personId"]),
            ("personFirstName", &["personFirstName"]),
            ("personLastName", &["personLastName"]),
            ("gender", &["gender"]),
            ("birthday", &["birthday"]),
            ("creationDate", &["creationDate"]),
            ("locationIP", &["locationIp", "locationIP"]),
            ("browserUsed", &["browserUsed"]),
            ("cityId", &["cityId"]),
            ("languages", &["languages"]),
            ("emails", &["emails"]),
        ],
        OpType::Update(2) => &[
            ("personId", &["personId"]),
            ("postId", &["postId"]),
            ("creationDate", &["creationDate"]),
        ],
        OpType::Update(3) => &[
            ("personId", &["personId"]),
            ("commentId", &["commentId"]),
            ("creationDate", &["creationDate"]),
        ],
        OpType::Update(4) => &[
            ("forumId", &["forumId"]),
            ("forumTitle", &["forumTitle"]),
            ("creationDate", &["creationDate"]),
            ("moderatorPersonId", &["moderatorPersonId"]),
        ],
        OpType::Update(5) => &[
            ("forumId", &["forumId"]),
            ("personId", &["personId"]),
            ("joinDate", &["joinDate"]),
        ],
        OpType::Update(6) => &[
            ("postId", &["postId"]),
            ("imageFile", &["imageFile"]),
            ("creationDate", &["creationDate"]),
            ("locationIP", &["locationIp", "locationIP"]),
            ("browserUsed", &["browserUsed"]),
            ("language", &["language"]),
            ("content", &["content"]),
            ("length", &["length"]),
            ("authorPersonId", &["authorPersonId"]),
            ("forumId", &["forumId"]),
            ("countryId", &["countryId"]),
        ],
        // The driver's creator names `tagIdauthorPersonIds` and
        // `tagreplyToCommentIdIds` differ from its getters' names
        // (`LdbcUpdate7AddComment.java:55-58`); either is accepted until the
        // file's keys are measured (rmp #110 open point).
        OpType::Update(7) => &[
            ("commentId", &["commentId"]),
            ("creationDate", &["creationDate"]),
            ("locationIP", &["locationIp", "locationIP"]),
            ("browserUsed", &["browserUsed"]),
            ("content", &["content"]),
            ("length", &["length"]),
            (
                "authorPersonId",
                &["authorPersonId", "tagIdauthorPersonIds"],
            ),
            ("countryId", &["countryId"]),
            ("replyToPostId", &["replyToPostId"]),
            (
                "replyToCommentId",
                &["replyToCommentId", "tagreplyToCommentIdIds"],
            ),
        ],
        OpType::Update(8) => &[
            ("person1Id", &["person1Id"]),
            ("person2Id", &["person2Id"]),
            ("creationDate", &["creationDate"]),
        ],
        other => return Err(format!("{} has no translation", other.code())),
    };
    let mut p = Parameters::new();
    for (name, keys) in map {
        p.insert((*name).to_owned(), value_of(field(op, keys)?));
    }
    if matches!(ty, OpType::Complex(3 | 4)) {
        let start = field(op, &["startDate"])?
            .as_i64()
            .ok_or("startDate is not an integer")?;
        let days = field(op, &["durationDays"])?
            .as_i64()
            .ok_or("durationDays is not an integer")?;
        p.insert("endDate".to_owned(), Value::Int(start + days * DAY_MS));
    }
    Ok(p)
}

/// One stage of an update: a GQL file run once per element of a JSON list.
struct Stage {
    /// The GQL file.
    file: &'static str,
    /// The JSON key of the list.
    list: &'static str,
    /// How an element becomes parameters.
    element: Element,
}

#[derive(Clone, Copy)]
enum Element {
    /// An integer, as this parameter.
    Int(&'static str),
    /// An organisation `{organizationId, year}` (or `[id, year]`), as
    /// `organisationId` and this parameter.
    Organisation(&'static str),
}

/// The stages of update `n` after its main statement, and whether a stage
/// runs only if the stage before returned a row (IU1's `WITH p, count(*)`).
fn stages(n: u8) -> (&'static [Stage], bool) {
    match n {
        1 => (
            &[
                Stage {
                    file: "interactive-update-1-add-person-tags",
                    list: "tagIds",
                    element: Element::Int("tagId"),
                },
                Stage {
                    file: "interactive-update-1-add-person-universities",
                    list: "studyAt",
                    element: Element::Organisation("classYear"),
                },
                Stage {
                    file: "interactive-update-1-add-person-companies",
                    list: "workAt",
                    element: Element::Organisation("workFrom"),
                },
            ],
            true,
        ),
        4 => (
            &[Stage {
                file: "interactive-update-4-add-forum-tags",
                list: "tagIds",
                element: Element::Int("tagId"),
            }],
            false,
        ),
        6 => (
            &[Stage {
                file: "interactive-update-6-add-post-tags",
                list: "tagIds",
                element: Element::Int("tagId"),
            }],
            false,
        ),
        7 => (
            &[Stage {
                file: "interactive-update-7-add-comment-tags",
                list: "tagIds",
                element: Element::Int("tagId"),
            }],
            false,
        ),
        _ => (&[], false),
    }
}

/// The parameters of one element of a stage: the main statement's
/// parameters plus the element's own.
fn element_params(base: &Parameters, e: Element, j: &J) -> Result<Parameters, String> {
    let mut p = base.clone();
    match e {
        Element::Int(name) => {
            let v = j
                .as_i64()
                .ok_or_else(|| format!("element {j} is not an integer"))?;
            p.insert(name.to_owned(), Value::Int(v));
        }
        Element::Organisation(year) => {
            let (id, y) = match j {
                J::Object(o) => (
                    field(o, &["organizationId", "organisationId"])?.as_i64(),
                    field(o, &["year"])?.as_i64(),
                ),
                J::Array(a) if a.len() == 2 => (a[0].as_i64(), a[1].as_i64()),
                _ => (None, None),
            };
            let (Some(id), Some(y)) = (id, y) else {
                return Err(format!("element {j} is not an organisation"));
            };
            p.insert("organisationId".to_owned(), Value::Int(id));
            p.insert(year.to_owned(), Value::Int(y));
        }
    }
    Ok(p)
}

// ---------------------------------------------------------------------
// Results and their comparison
// ---------------------------------------------------------------------

/// How a result column compares with its expected field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// An integer, exactly; an integral `FLOAT64` counts as its integer
    /// (IC13's `totalCost`).
    Int,
    /// A string or NULL, exactly.
    Text,
    /// A boolean, exactly.
    Bool,
    /// An integer within this distance: the driver's `LdbcQuery7Result`
    /// accepts a `minutesLatency` off by one (`leapSecondDelta`,
    /// `LdbcQuery7Result.java` `equals`).
    IntWithin(i64),
    /// A number equal to 10 decimal places, each rounded up: the driver's
    /// `ValidationEquality.doubleEquals` (`DecimalFormat("#.##########")`,
    /// `RoundingMode.CEILING`), IC14's `pathWeight`.
    Float,
    /// A list of integers, in order: IC14's `personIdsInPath`
    /// (`LdbcQuery14Result.personIdPathsEqual`).
    IntList,
    /// A list of strings compared as the driver's `ListUtils.listsEqual`
    /// does: the same length and the same set. A NULL list is empty, as
    /// R-LDBCI's handlers read it (`CypherDb.java` `InteractiveQuery1`,
    /// `InteractiveQuery12`).
    TextSet,
    /// IC1's organisations: a list of `[name, year, place]` lists against
    /// the driver's `{organizationName, year, placeName}` objects, compared
    /// as `ListUtils.listsEqual` does; a NULL list is empty.
    OrgSet,
}

/// A result column, the expected result's field it is compared with (the
/// first of `keys` present), and how.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FieldSpec {
    pub(crate) column: &'static str,
    pub(crate) keys: &'static [&'static str],
    pub(crate) kind: Kind,
}

const fn f(column: &'static str, keys: &'static [&'static str], kind: Kind) -> FieldSpec {
    FieldSpec { column, keys, kind }
}

/// A read's expected result: a list of rows, or one row (the driver's
/// `SingletonOperationHandler` reports the first record).
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReadSpec {
    pub(crate) fields: &'static [FieldSpec],
    pub(crate) singleton: bool,
    /// The rows compare as a set, and only this column in order: IC14,
    /// whose order of paths of equal weight is unspecified (driver
    /// `DbValidator.java:117-128`, `LdbcQuery14Result.resultListEqual`).
    /// `None`: the rows compare in order (`List.equals`).
    pub(crate) set_ordered_by: Option<&'static str>,
}

const IS1: &[FieldSpec] = &[
    f("firstName", &["firstName"], Kind::Text),
    f("lastName", &["lastName"], Kind::Text),
    f("birthday", &["birthday"], Kind::Int),
    f("locationIP", &["locationIp", "locationIP"], Kind::Text),
    f("browserUsed", &["browserUsed"], Kind::Text),
    f("cityId", &["cityId"], Kind::Int),
    f("gender", &["gender"], Kind::Text),
    f("creationDate", &["creationDate"], Kind::Int),
];
const IS3: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("firstName", &["firstName"], Kind::Text),
    f("lastName", &["lastName"], Kind::Text),
    f(
        "friendshipCreationDate",
        &["friendshipCreationDate"],
        Kind::Int,
    ),
];
const IS4: &[FieldSpec] = &[
    f("messageCreationDate", &["messageCreationDate"], Kind::Int),
    f("messageContent", &["messageContent"], Kind::Text),
];
const IS5: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("firstName", &["firstName"], Kind::Text),
    f("lastName", &["lastName"], Kind::Text),
];
const IS7: &[FieldSpec] = &[
    f("commentId", &["commentId"], Kind::Int),
    f("commentContent", &["commentContent"], Kind::Text),
    f("commentCreationDate", &["commentCreationDate"], Kind::Int),
    f("replyAuthorId", &["replyAuthorId"], Kind::Int),
    f(
        "replyAuthorFirstName",
        &["replyAuthorFirstName"],
        Kind::Text,
    ),
    f("replyAuthorLastName", &["replyAuthorLastName"], Kind::Text),
    f(
        "replyAuthorKnowsOriginalMessageAuthor",
        &[
            "isReplyAuthorKnowsOriginalMessageAuthor",
            "replyAuthorKnowsOriginalMessageAuthor",
        ],
        Kind::Bool,
    ),
];
const IC2: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("postOrCommentId", &["messageId"], Kind::Int),
    f("postOrCommentContent", &["messageContent"], Kind::Text),
    f(
        "postOrCommentCreationDate",
        &["messageCreationDate"],
        Kind::Int,
    ),
];
const IC3: &[FieldSpec] = &[
    f("friendId", &["personId"], Kind::Int),
    f("friendFirstName", &["personFirstName"], Kind::Text),
    f("friendLastName", &["personLastName"], Kind::Text),
    f("xCount", &["xCount"], Kind::Int),
    f("yCount", &["yCount"], Kind::Int),
    f("xyCount", &["count"], Kind::Int),
];
const IC4_6: &[FieldSpec] = &[
    f("tagName", &["tagName"], Kind::Text),
    f("postCount", &["postCount"], Kind::Int),
];
const IC5: &[FieldSpec] = &[
    f("forumName", &["forumTitle"], Kind::Text),
    f("postCount", &["postCount"], Kind::Int),
];
const IC7: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("likeCreationDate", &["likeCreationDate"], Kind::Int),
    f("commentOrPostId", &["messageId"], Kind::Int),
    f("commentOrPostContent", &["messageContent"], Kind::Text),
    f("minutesLatency", &["minutesLatency"], Kind::IntWithin(1)),
    f("isNew", &["isNew", "new"], Kind::Bool),
];
const IC8: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("commentCreationDate", &["commentCreationDate"], Kind::Int),
    f("commentId", &["commentId"], Kind::Int),
    f("commentContent", &["commentContent"], Kind::Text),
];
const IC9: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("commentOrPostId", &["messageId"], Kind::Int),
    f("commentOrPostContent", &["messageContent"], Kind::Text),
    f(
        "commentOrPostCreationDate",
        &["messageCreationDate"],
        Kind::Int,
    ),
];
const IC11: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("organizationName", &["organizationName"], Kind::Text),
    f(
        "organizationWorkFromYear",
        &["organizationWorkFromYear"],
        Kind::Int,
    ),
];
const IC13: &[FieldSpec] = &[f("shortestPathLength", &["shortestPathLength"], Kind::Int)];
const IC1: &[FieldSpec] = &[
    f("friendId", &["friendId"], Kind::Int),
    f("friendLastName", &["friendLastName"], Kind::Text),
    f("distanceFromPerson", &["distanceFromPerson"], Kind::Int),
    f("friendBirthday", &["friendBirthday"], Kind::Int),
    f("friendCreationDate", &["friendCreationDate"], Kind::Int),
    f("friendGender", &["friendGender"], Kind::Text),
    f("friendBrowserUsed", &["friendBrowserUsed"], Kind::Text),
    f("friendLocationIp", &["friendLocationIp"], Kind::Text),
    f("friendEmails", &["friendEmails"], Kind::TextSet),
    f("friendLanguages", &["friendLanguages"], Kind::TextSet),
    f("friendCityName", &["friendCityName"], Kind::Text),
    f("friendUniversities", &["friendUniversities"], Kind::OrgSet),
    f("friendCompanies", &["friendCompanies"], Kind::OrgSet),
];
const IC10: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("commonInterestScore", &["commonInterestScore"], Kind::Int),
    f("personGender", &["personGender"], Kind::Text),
    f("personCityName", &["personCityName"], Kind::Text),
];
const IC12: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("tagNames", &["tagNames"], Kind::TextSet),
    f("replyCount", &["replyCount"], Kind::Int),
];
const IC14: &[FieldSpec] = &[
    f("personIdsInPath", &["personIdsInPath"], Kind::IntList),
    f("pathWeight", &["pathWeight"], Kind::Float),
];
const IS2: &[FieldSpec] = &[
    f("messageId", &["messageId"], Kind::Int),
    f("messageContent", &["messageContent"], Kind::Text),
    f("messageCreationDate", &["messageCreationDate"], Kind::Int),
    f("postId", &["originalPostId"], Kind::Int),
    f("personId", &["originalPostAuthorId"], Kind::Int),
    f(
        "personFirstName",
        &["originalPostAuthorFirstName"],
        Kind::Text,
    ),
    f(
        "personLastName",
        &["originalPostAuthorLastName"],
        Kind::Text,
    ),
];
const IS6: &[FieldSpec] = &[
    f("forumId", &["forumId"], Kind::Int),
    f("forumTitle", &["forumTitle"], Kind::Text),
    f("moderatorId", &["moderatorId"], Kind::Int),
    f("moderatorFirstName", &["moderatorFirstName"], Kind::Text),
    f("moderatorLastName", &["moderatorLastName"], Kind::Text),
];

/// The result spec of a translated read: GQL columns to the `@JsonProperty`
/// names of driver v1.2.0's `Ldbc*Result.java`.
#[must_use]
pub(crate) fn read_spec(ty: OpType) -> Option<ReadSpec> {
    let (fields, singleton) = match ty {
        OpType::Short(1) => (IS1, true),
        OpType::Short(2) => (IS2, false),
        OpType::Short(3) => (IS3, false),
        OpType::Short(4) => (IS4, true),
        OpType::Short(5) => (IS5, true),
        OpType::Short(6) => (IS6, true),
        OpType::Short(7) => (IS7, false),
        OpType::Complex(1) => (IC1, false),
        OpType::Complex(2) => (IC2, false),
        OpType::Complex(3) => (IC3, false),
        OpType::Complex(4 | 6) => (IC4_6, false),
        OpType::Complex(5) => (IC5, false),
        OpType::Complex(7) => (IC7, false),
        OpType::Complex(8) => (IC8, false),
        OpType::Complex(9) => (IC9, false),
        OpType::Complex(10) => (IC10, false),
        OpType::Complex(11) => (IC11, false),
        OpType::Complex(12) => (IC12, false),
        OpType::Complex(13) => (IC13, true),
        OpType::Complex(14) => (IC14, false),
        _ => return None,
    };
    let set_ordered_by = (ty == OpType::Complex(14)).then_some("pathWeight");
    Some(ReadSpec {
        fields,
        singleton,
        set_ordered_by,
    })
}

/// The integer of an lpg value: an `INT64`, or a `FLOAT64` with an integral
/// value in range.
fn int_of(v: &Value) -> Option<i64> {
    match v {
        Value::Int(i) => Some(*i),
        Value::Float(x) if x.fract() == 0.0 && x.abs() < 9.0e15 => Some(*x as i64),
        _ => None,
    }
}

/// Whether lpg value `v` equals JSON value `j` under `kind`.
fn same(kind: Kind, v: &Value, j: &J) -> bool {
    match kind {
        Kind::Int => int_of(v).is_some_and(|i| j.as_i64() == Some(i)),
        Kind::IntWithin(d) => {
            int_of(v).is_some_and(|i| j.as_i64().is_some_and(|e| (i - e).abs() <= d))
        }
        Kind::Text => match (v, j) {
            (Value::Null, J::Null) => true,
            (Value::String(s), J::String(t)) => **s == **t,
            _ => false,
        },
        Kind::Bool => matches!((v, j), (Value::Bool(a), J::Bool(b)) if a == b),
        Kind::Float => {
            let x = match v {
                Value::Int(i) => *i as f64,
                Value::Float(x) => *x,
                _ => return false,
            };
            j.as_f64().is_some_and(|e| ceil10(x) == ceil10(e))
        }
        Kind::IntList => match (list_of(v), j.as_array()) {
            (Some(l), Some(a)) => {
                l.len() == a.len()
                    && l.iter()
                        .zip(a)
                        .all(|(x, e)| int_of(x).is_some_and(|i| e.as_i64() == Some(i)))
            }
            _ => false,
        },
        Kind::TextSet => {
            let got: Option<Vec<&str>> = list_of(v).and_then(|l| {
                l.iter()
                    .map(|x| match x {
                        Value::String(s) => Some(&**s),
                        _ => None,
                    })
                    .collect()
            });
            let want: Option<Vec<&str>> =
                j.as_array().and_then(|a| a.iter().map(J::as_str).collect());
            match (got, want) {
                (Some(g), Some(w)) => lists_equal(&g, &w),
                _ => false,
            }
        }
        Kind::OrgSet => {
            let got: Option<Vec<(&str, i64, &str)>> = list_of(v).and_then(|l| {
                l.iter()
                    .map(|x| match list_of(x)? {
                        [Value::String(n), y, Value::String(p)] => Some((&**n, int_of(y)?, &**p)),
                        _ => None,
                    })
                    .collect()
            });
            let want: Option<Vec<(&str, i64, &str)>> = j.as_array().and_then(|a| {
                a.iter()
                    .map(|o| {
                        Some((
                            o.get("organizationName")?.as_str()?,
                            o.get("year")?.as_i64()?,
                            o.get("placeName")?.as_str()?,
                        ))
                    })
                    .collect()
            });
            match (got, want) {
                (Some(g), Some(w)) => lists_equal(&g, &w),
                _ => false,
            }
        }
    }
}

/// `x` to 10 decimal places, rounded up, as the driver's
/// `ValidationEquality.doubleEquals` formats it; the scaling by 10^10 is
/// exact for IC14's weights, multiples of 0.5.
fn ceil10(x: f64) -> f64 {
    (x * 1e10).ceil()
}

/// The elements of a list value; NULL is the empty list, as R-LDBCI's
/// handlers read a NULL list (`CypherDb.java`).
fn list_of(v: &Value) -> Option<&[Value]> {
    match v {
        Value::Null => Some(&[]),
        Value::List(l) => Some(l),
        _ => None,
    }
}

/// The driver's `ListUtils.listsEqual`: the same length and the same set
/// of elements.
fn lists_equal<T: Ord>(a: &[T], b: &[T]) -> bool {
    a.len() == b.len()
        && a.iter().collect::<std::collections::BTreeSet<_>>()
            == b.iter().collect::<std::collections::BTreeSet<_>>()
}

/// Compares the result `columns` and `rows` of a read with its expected
/// JSON result under `spec`: row by row in order (the driver compares result
/// lists with `List.equals`), each field under its kind; for IC14
/// ([`ReadSpec::set_ordered_by`]) as a set of rows whose ordering column is
/// in order. A singleton compares the first row.
///
/// # Errors
///
/// A message naming the first differing row and field, with the expected
/// row and the actual row.
pub(crate) fn compare(
    spec: &ReadSpec,
    columns: &[String],
    rows: &[Vec<Value>],
    expected: &J,
) -> Result<(), String> {
    let mut at = Vec::with_capacity(spec.fields.len());
    for fs in spec.fields {
        let i = columns.iter().position(|c| c == fs.column).ok_or_else(|| {
            format!(
                "the result has no column {} (columns {columns:?})",
                fs.column
            )
        })?;
        at.push(i);
    }
    let show = |r: &[Value]| -> String {
        spec.fields
            .iter()
            .zip(&at)
            .map(|(fs, &i)| format!("{} = {:?}", fs.column, r[i]))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let want: Vec<&J> = if spec.singleton {
        vec![expected]
    } else {
        expected
            .as_array()
            .ok_or_else(|| format!("the expected result is not a list: {expected}"))?
            .iter()
            .collect()
    };
    let got: &[Vec<Value>] = if spec.singleton {
        &rows[..rows.len().min(1)]
    } else {
        rows
    };
    if want.len() != got.len() {
        let shown: Vec<String> = got.iter().take(5).map(|r| show(r)).collect();
        return Err(format!(
            "{} rows, expected {}; first actual rows: [{}]; expected: {expected}",
            got.len(),
            want.len(),
            shown.join("; ")
        ));
    }
    let mut objs = Vec::with_capacity(want.len());
    for (n, w) in want.iter().enumerate() {
        objs.push(
            w.as_object()
                .ok_or_else(|| format!("expected row {n} is not an object: {w}"))?,
        );
    }
    // The first field of row `g` that differs from expected row `obj`: its
    // index in `spec.fields` and its expected value.
    let differs =
        |obj: &serde_json::Map<String, J>, g: &[Value]| -> Result<Option<(usize, J)>, String> {
            for (k, (fs, &i)) in spec.fields.iter().zip(&at).enumerate() {
                let ev = field(obj, fs.keys)?;
                if !same(fs.kind, &g[i], ev) {
                    return Ok(Some((k, ev.clone())));
                }
            }
            Ok(None)
        };
    if let Some(col) = spec.set_ordered_by {
        // The driver's `resultListEqual`: `ListUtils.listsEqual` over the
        // rows (the same length and the same set), then the ordering
        // column row by row.
        for (n, obj) in objs.iter().enumerate() {
            let mut found = false;
            for g in got {
                if differs(obj, g)
                    .map_err(|e| format!("expected row {n}: {e}"))?
                    .is_none()
                {
                    found = true;
                    break;
                }
            }
            if !found {
                return Err(format!(
                    "expected row {n} is not in the result\n  expected row: {}",
                    want[n]
                ));
            }
        }
        for (n, g) in got.iter().enumerate() {
            let mut found = false;
            for obj in &objs {
                if differs(obj, g)?.is_none() {
                    found = true;
                    break;
                }
            }
            if !found {
                return Err(format!(
                    "actual row {n} is not expected\n  actual row: {}",
                    show(g)
                ));
            }
        }
        let (k, fs) = spec
            .fields
            .iter()
            .enumerate()
            .find(|(_, fs)| fs.column == col)
            .ok_or_else(|| format!("no field {col}"))?;
        for (n, (obj, g)) in objs.iter().zip(got).enumerate() {
            let ev = field(obj, fs.keys).map_err(|e| format!("expected row {n}: {e}"))?;
            if !same(fs.kind, &g[at[k]], ev) {
                return Err(format!(
                    "row {n}, {col} out of order: expected {ev}, actual {:?}\n  actual row: {}",
                    g[at[k]],
                    show(g)
                ));
            }
        }
        return Ok(());
    }
    for (n, (obj, g)) in objs.iter().zip(got).enumerate() {
        if let Some((k, ev)) = differs(obj, g).map_err(|e| format!("expected row {n}: {e}"))? {
            let (fs, i) = (&spec.fields[k], at[k]);
            return Err(format!(
                "row {n}, field {} ({:?}): expected {ev}, actual {:?}\n  expected row: {}\n  actual row:   {}",
                fs.column,
                fs.kind,
                g[i],
                want[n],
                show(g)
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------
// The validation file
// ---------------------------------------------------------------------

/// One line of the validation file.
#[derive(Debug, Clone)]
pub(crate) struct Line {
    /// Its number, from 1.
    pub(crate) number: u64,
    pub(crate) ty: OpType,
    pub(crate) op: serde_json::Map<String, J>,
    pub(crate) expected: J,
}

/// Parses line `number` of the validation file: a JSON object, `|`, then
/// a JSON value. The first value is read as JSON, so a `|` inside one of its
/// strings is not taken for the separator.
///
/// # Errors
///
/// A message naming the line.
pub(crate) fn parse_line(text: &str, number: u64) -> Result<Line, String> {
    let mut stream = serde_json::Deserializer::from_str(text).into_iter::<J>();
    let op = match stream.next() {
        Some(Ok(J::Object(o))) => o,
        Some(Ok(v)) => {
            return Err(format!(
                "line {number}: the operation is not an object: {v}"
            ));
        }
        Some(Err(e)) => return Err(format!("line {number}: the operation: {e}")),
        None => return Err(format!("line {number}: empty")),
    };
    let rest = text[stream.byte_offset()..].trim_start();
    let rest = rest
        .strip_prefix('|')
        .ok_or_else(|| format!("line {number}: no `|` after the operation"))?;
    let expected: J = serde_json::from_str(rest.trim())
        .map_err(|e| format!("line {number}: the expected result: {e}"))?;
    let ty = deduce(&op).map_err(|e| format!("line {number}: {e}"))?;
    Ok(Line {
        number,
        ty,
        op,
        expected,
    })
}

/// Extracts the member `member` of the validation archive (`validation_params-sf0.1.csv`,
/// a top-level member) once into `<cache>/prepared/extract/<checksum>-<member>` and
/// returns its path. The name is matched exactly: the archive also holds macOS
/// AppleDouble members (`._validation_params-sf0.1.csv`, measured on
/// 2026-12-12), which a suffix pattern would match first. GNU tar's
/// `--occurrence=1` stops reading the archive after the member.
///
/// # Errors
///
/// A message naming the archive.
pub(crate) fn extract_member(
    cache: &Path,
    file: &DatasetFile,
    member: &str,
) -> Result<PathBuf, String> {
    let checksum = file.entry.checksum.to_string();
    let dir = cache.join("prepared").join("extract");
    let target = dir.join(format!("{}-{}", safe(&checksum), safe(member)));
    if target.is_file() {
        return Ok(target);
    }
    file.entry.checksum.verify(&file.path)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".{}.tmp-{}", safe(member), std::process::id()));
    let out = std::fs::File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    let mut zstd = Command::new("zstd")
        .arg("-dcq")
        .arg(&file.path)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("run zstd: {e}"))?;
    let input = zstd.stdout.take().ok_or("zstd stdout")?;
    // The archive's libarchive extended headers make GNU tar warn on
    // stderr; the warnings are not errors.
    let tar = Command::new("tar")
        .args(["-x", "-O", "--occurrence=1"])
        .arg(member)
        .stdin(input)
        .stdout(out)
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("run tar: {e}"))?;
    // tar may stop before zstd ends: zstd then fails on a closed pipe.
    let _ = zstd.kill();
    let _ = zstd.wait();
    let size = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    if !tar.success() || size == 0 {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "tar -x {member} from {} failed: {tar}, {size} bytes",
            file.path.display()
        ));
    }
    std::fs::rename(&tmp, &target).map_err(|e| format!("rename into {}: {e}", target.display()))?;
    Ok(target)
}

// ---------------------------------------------------------------------
// The replay
// ---------------------------------------------------------------------

/// What the replay ran.
#[derive(Debug, Clone, Default)]
pub(crate) struct Replayed {
    /// Lines read.
    pub(crate) lines: u64,
    /// Per type: operations compared or applied, and reads skipped.
    pub(crate) per_type: BTreeMap<OpType, (u64, u64)>,
    /// Reads refused by the memory cap while other reads ran, and run
    /// again alone ([`check_reads`]).
    pub(crate) rerun: u64,
    /// Updates refused by the memory cap while reads ran, and run again
    /// alone once those reads ended ([`replay`], rmp #191).
    pub(crate) update_rerun: u64,
}

/// The next this many updates of [`replay`] fail as if the memory cap had
/// refused their commit, without running: the regression test of the
/// update re-run (rmp #191) sets it. Each test runs in its own process
/// under nextest, and no other test sets it.
pub(crate) static REFUSE_UPDATES: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

/// The wall times of the operations of one type, printed by [`replay`]
/// (rmp #110: they locate the types that make the replay long; nothing
/// checks them): a read is timed from the
/// start of its statement to its compared result while other reads are in
/// flight, so its time includes their contention; an update is timed alone.
#[derive(Debug, Clone, Copy, Default)]
struct Timing {
    /// Operations timed.
    count: u64,
    /// Their sum.
    total: std::time::Duration,
    /// The longest, and its line.
    max: (std::time::Duration, u64),
}

impl Timing {
    fn add(&mut self, took: std::time::Duration, line: u64) {
        self.count += 1;
        self.total += took;
        if took > self.max.0 {
            self.max = (took, line);
        }
    }
}

/// `timing` as one line per type, by total time, longest first.
fn timing_table(timing: &BTreeMap<OpType, Timing>) -> String {
    let mut v: Vec<(&OpType, &Timing)> = timing.iter().collect();
    v.sort_by_key(|e| std::cmp::Reverse(e.1.total));
    v.iter()
        .map(|(ty, t)| {
            format!(
                "{} n={} total={:.1}s mean={:.1}ms max={:.1}ms (line {})",
                ty.code(),
                t.count,
                t.total.as_secs_f64(),
                t.total.as_secs_f64() * 1e3 / t.count.max(1) as f64,
                t.max.0.as_secs_f64() * 1e3,
                t.max.1
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Where a read runs: in its own auto-committed statement of a session, or
/// in an open transaction (the replay's snapshot transactions).
#[derive(Clone, Copy)]
pub(crate) enum On<'a> {
    Session(&'a Session),
    Tx(&'a Transaction),
}

impl On<'_> {
    async fn execute(&self, gql: &str, params: Parameters) -> Result<ResultStream, Error> {
        match self {
            On::Session(s) => s.execute(gql, params).await,
            On::Tx(t) => t.execute(gql, params).await,
        }
    }
}

/// The rows of `text` (with `USE graph` before it) and `params`.
pub(crate) async fn read(
    on: On<'_>,
    graph: &str,
    text: &str,
    params: Parameters,
) -> Result<(Vec<String>, Vec<Vec<Value>>), String> {
    let gql = format!("USE {graph}\n{text}");
    let mut st = on.execute(&gql, params).await.map_err(|e| format!("{e}"))?;
    let columns = st.columns().to_vec();
    let mut rows = Vec::new();
    while let Some(r) = st.next().await.map_err(|e| format!("{e}"))? {
        rows.push(r);
    }
    Ok((columns, rows))
}

/// Runs the translated read `ty` with `params` on graph `graph`, its file as
/// it stands (the source's final `LIMIT n` is in the file since rmp #164).
/// IC13 with no row is one row of -1, as R-LDBCI's
/// `CypherIC13OperationHandler` reports zero records (no path, or no such
/// person).
///
/// # Errors
///
/// The statement's error.
///
/// # Panics
///
/// If `ty` is an update or a not expressible type.
pub(crate) async fn run_read(
    on: On<'_>,
    graph: &str,
    ty: OpType,
    params: Parameters,
) -> Result<(Vec<String>, Vec<Vec<Value>>), String> {
    let st = status(ty);
    assert!(
        !matches!(ty, OpType::Update(_)) && st != Status::NotExpressible,
        "{} is not a translated read",
        ty.code()
    );
    let (columns, rows) = read(on, graph, gql(&ty.name()), params).await?;
    if ty == OpType::Complex(13) && rows.is_empty() {
        return Ok((columns, vec![vec![Value::Int(-1)]]));
    }
    Ok((columns, rows))
}

/// Runs update `line` in one transaction: its main statement, then each
/// stage's statement once per element of its list (a gated stage runs only
/// if the stage before returned a row).
async fn update(s: &Session, graph: &str, line: &Line, n: u8) -> Result<(), String> {
    // A compare-exchange loop: `fetch_update` is deprecated on the current
    // toolchain and `try_update` is newer than the MSRV (1.89).
    let mut left = REFUSE_UPDATES.load(std::sync::atomic::Ordering::Relaxed);
    while left > 0 {
        match REFUSE_UPDATES.compare_exchange_weak(
            left,
            left - 1,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        ) {
            Ok(_) => {
                return Err("commit: 51N72: memory cap reached (injected by a test)".to_owned());
            }
            Err(now) => left = now,
        }
    }
    let base = params_of(line.ty, &line.op)?;
    let tx = s
        .begin(TransactionOptions::default())
        .await
        .map_err(|e| format!("begin: {e}"))?;
    let r: Result<(), String> = {
        let run = |text: &'static str, p: Parameters| {
            let tx = &tx;
            async move {
                let gql = format!("USE {graph}\n{text}");
                let mut st = tx.execute(&gql, p).await.map_err(|e| format!("{e}"))?;
                let mut rows = 0u64;
                while st.next().await.map_err(|e| format!("{e}"))?.is_some() {
                    rows += 1;
                }
                Ok::<u64, String>(rows)
            }
        };
        async {
            run(gql(&line.ty.name()), base.clone()).await?;
            let (stages, gated) = stages(n);
            for st in stages {
                let list = field(&line.op, &[st.list])?
                    .as_array()
                    .ok_or_else(|| format!("{} is not a list", st.list))?;
                let mut matched = 0u64;
                for e in list {
                    matched += run(gql(st.file), element_params(&base, st.element, e)?).await?;
                }
                if gated && matched == 0 {
                    break;
                }
            }
            Ok(())
        }
        .await
    };
    match r {
        Ok(()) => tx.commit().await.map_err(|e| format!("commit: {e}")),
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e)
        }
    }
}

/// The failure text of `line`: the line number, the operation, its JSON,
/// the expected result and `e`.
fn failure(line: &Line, e: &str) -> String {
    format!(
        "LDBC SNB validation line {}, {} ({}): {e}\n  operation: {}\n  expected: {}",
        line.number,
        line.ty.code(),
        line.ty.name(),
        J::Object(line.op.clone()),
        line.expected
    )
}

/// Runs the translated read `line` on graph `graph` in `on` and compares
/// its result with the expected one. The error says whether the statement
/// was refused by the memory cap (51N72, FR-LIM-007) rather than answered.
async fn check_read(on: On<'_>, graph: &str, line: &Line) -> Result<(), (bool, String)> {
    let spec = read_spec(line.ty).ok_or_else(|| (false, failure(line, "no result spec")))?;
    let params = params_of(line.ty, &line.op).map_err(|e| (false, failure(line, &e)))?;
    let (columns, rows) = run_read(on, graph, line.ty, params)
        .await
        .map_err(|e| (e.starts_with("51N72"), failure(line, &e)))?;
    compare(&spec, &columns, &rows, &line.expected).map_err(|e| (false, failure(line, &e)))
}

/// A read in flight: its line, and the spare snapshot transaction begun with
/// its own, on the same snapshot.
struct Flight {
    line: Line,
    spare: Transaction,
    sessions: [Session; 2],
}

/// What a read in flight gave.
enum Outcome {
    Passed,
    /// Refused by the memory cap: run again alone in its spare transaction.
    Refused,
    Failed(String),
}

async fn begin_snapshot(s: &Session) -> Result<Transaction, String> {
    s.begin(TransactionOptions {
        isolation: Isolation::Snapshot,
        ..TransactionOptions::default()
    })
    .await
    .map_err(|e| format!("begin a snapshot transaction: {e}"))
}

/// The state of a replay: the free reader sessions, the reads in flight,
/// and the failure of the smallest line found so far.
struct Readers<'a> {
    graph: &'a str,
    free: Vec<Session>,
    set: tokio::task::JoinSet<(Flight, Outcome, std::time::Duration)>,
    refused: Vec<Flight>,
    first: Option<(u64, String)>,
    rerun: u64,
    timing: BTreeMap<OpType, Timing>,
}

impl Readers<'_> {
    fn fail(&mut self, n: u64, e: String) {
        if self.first.as_ref().is_none_or(|(m, _)| n < *m) {
            self.first = Some((n, e));
        }
    }

    /// Ends `flight`: returns its sessions, or keeps it for a solo run.
    async fn finish(&mut self, flight: Flight, outcome: Outcome, took: std::time::Duration) {
        self.timing
            .entry(flight.line.ty)
            .or_default()
            .add(took, flight.line.number);
        match outcome {
            Outcome::Refused => self.refused.push(flight),
            other => {
                if let Outcome::Failed(e) = other {
                    self.fail(flight.line.number, e);
                }
                let _ = flight.spare.rollback().await;
                self.free.extend(flight.sessions);
            }
        }
    }

    /// Waits for one read in flight to end.
    async fn join_one(&mut self) {
        if let Some(r) = self.set.join_next().await {
            let (flight, outcome, took) = r.expect("a read task does not panic");
            self.finish(flight, outcome, took).await;
        }
    }

    /// Waits for every read in flight, then runs each refused read alone
    /// in its spare transaction, on the snapshot it was begun on.
    async fn drain(&mut self) {
        while !self.set.is_empty() {
            self.join_one().await;
        }
        let mut refused = std::mem::take(&mut self.refused);
        refused.sort_by_key(|f| f.line.number);
        for f in refused {
            self.rerun += 1;
            let started = std::time::Instant::now();
            if let Err((_, e)) = check_read(On::Tx(&f.spare), self.graph, &f.line).await {
                self.fail(f.line.number, e);
            }
            self.timing
                .entry(f.line.ty)
                .or_default()
                .add(started.elapsed(), f.line.number);
            let _ = f.spare.rollback().await;
            self.free.extend(f.sessions);
        }
    }

    /// Starts the read `line` on the state every update applied so far
    /// left: two snapshot transactions are begun now, one runs the read
    /// while other reads and later updates run, the other is kept to run
    /// it again alone if the memory cap refuses the first.
    async fn start(&mut self, line: Line) -> Result<(), String> {
        while self.free.len() < 2 {
            if self.set.is_empty() {
                // Every session waits in a refused read.
                self.drain().await;
            } else {
                self.join_one().await;
            }
        }
        if !self.refused.is_empty() {
            self.drain().await;
        }
        let sessions = [
            self.free.pop().expect("a free session"),
            self.free.pop().expect("a free session"),
        ];
        let tx = begin_snapshot(&sessions[0]).await?;
        let spare = begin_snapshot(&sessions[1]).await?;
        let graph = self.graph.to_owned();
        self.set.spawn(async move {
            let started = std::time::Instant::now();
            let outcome = match check_read(On::Tx(&tx), &graph, &line).await {
                Ok(()) => Outcome::Passed,
                Err((true, _)) => Outcome::Refused,
                Err((false, e)) => Outcome::Failed(e),
            };
            let took = started.elapsed();
            let _ = tx.rollback().await;
            (
                Flight {
                    line,
                    spare,
                    sessions,
                },
                outcome,
                took,
            )
        });
        Ok(())
    }
}

/// Replays the validation file `path` on graph `graph` (module
/// documentation). Every update is applied on `updater` in file order, each
/// in its own transaction. Each read runs in a snapshot transaction begun
/// right after the updates before it, so it sees exactly the state a serial
/// replay shows it, while later updates and other reads go on (lpg takes
/// the snapshot at `begin`, `Engine::begin`); `readers` sessions run the
/// reads, two per read in flight. A read that the memory cap refuses while
/// others run is run again alone in a second snapshot transaction begun
/// with its first ([`Readers::start`]); a refusal then fails. An update
/// that the memory cap refuses while reads are in flight runs again alone
/// once they have ended ([`Readers::drain`], rmp #191); a refusal then
/// fails. The reads of the not expressible types are counted as skipped.
///
/// # Errors
///
/// The failure of the smallest line number found, or the first failing
/// update: the line number, the operation, its JSON, and the expected and
/// actual results. No read starts after a failure is found.
///
/// # Panics
///
/// If there are fewer than two `readers`.
pub(crate) async fn replay(
    updater: &Session,
    readers: Vec<Session>,
    graph: &str,
    path: &Path,
) -> Result<Replayed, String> {
    assert!(readers.len() >= 2, "the replay needs two reader sessions");
    let file = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut out = Replayed::default();
    let mut r = Readers {
        graph,
        free: readers,
        set: tokio::task::JoinSet::new(),
        refused: Vec::new(),
        first: None,
        rerun: 0,
        timing: BTreeMap::new(),
    };
    for (i, text) in std::io::BufReader::new(file).lines().enumerate() {
        let number = i as u64 + 1;
        let text = text.map_err(|e| format!("read {} line {number}: {e}", path.display()))?;
        if text.trim().is_empty() {
            continue;
        }
        if r.first.is_some() {
            break;
        }
        out.lines += 1;
        if out.lines % 2_000 == 0 {
            eprintln!(
                "NOTE: ldbc-snb replay: {} lines read, {} reads run again",
                out.lines, r.rerun
            );
        }
        if out.lines % 20_000 == 0 {
            eprintln!(
                "NOTE: ldbc-snb replay timing after {} lines: {}",
                out.lines,
                timing_table(&r.timing)
            );
        }
        let line = parse_line(&text, number)?;
        let entry = out.per_type.entry(line.ty).or_default();
        if let OpType::Update(n) = line.ty {
            let started = std::time::Instant::now();
            match update(updater, graph, &line, n).await {
                Ok(()) => {}
                // Refused by the memory cap while reads held their
                // workspaces (rmp #191 FINDING: the commit's page-copy
                // reservation passes alone): as a refused read, it runs
                // again alone, once the reads in flight have ended. Its
                // transaction was rolled back, and no later line has
                // started, so the order of the file is kept.
                Err(e) if e.contains("51N72") => {
                    r.drain().await;
                    out.update_rerun += 1;
                    if let Err(e) = update(updater, graph, &line, n).await {
                        r.fail(number, failure(&line, &e));
                    }
                }
                Err(e) => r.fail(number, failure(&line, &e)),
            }
            r.timing
                .entry(line.ty)
                .or_default()
                .add(started.elapsed(), number);
            entry.0 += 1;
        } else if status(line.ty) == Status::NotExpressible {
            entry.1 += 1;
        } else {
            entry.0 += 1;
            r.start(line).await?;
        }
    }
    r.drain().await;
    out.rerun = r.rerun;
    eprintln!(
        "NOTE: ldbc-snb replay timing after {} lines: {}",
        out.lines,
        timing_table(&r.timing)
    );
    r.first.map_or(Ok(out), |(_, e)| Err(e))
}

#[cfg(test)]
mod tests {
    //! Unit tests of the pure parts on synthetic inputs (no LDBC content).

    use super::*;

    #[test]
    fn stems_of_ldbc_file_names() {
        assert_eq!(
            stem_of("person_knows_person_0_0.csv"),
            Some("person_knows_person")
        );
        assert_eq!(stem_of("post_0_0.csv"), Some("post"));
        assert_eq!(stem_of("updateStream_0_0_forum.csv"), None);
        assert_eq!(stem_of("post_0_0.csv.crc"), None);
        assert!(is_graph_file(Path::new("x/dynamic/person_0_0.csv")));
        assert!(!is_graph_file(Path::new("x/updateStream_0_0_person.csv")));
    }

    #[test]
    fn every_table_name_is_unique_and_every_type_has_a_status() {
        let t = SnbConverter.tables();
        let names: HashSet<&str> = t.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names.len(), t.len());
        assert_eq!(t.len(), 11 + EDGE_FILES.len());
        let all = OpType::all();
        assert_eq!(all.len(), 29);
        for ty in all {
            let st = status(ty);
            let read = !matches!(ty, OpType::Update(_));
            if read && st != Status::NotExpressible {
                assert!(read_spec(ty).is_some(), "{} has no result spec", ty.code());
            }
        }
    }

    #[test]
    fn array_fields_keep_their_elements_and_escape_backslashes() {
        assert_eq!(array_field("si;en"), "si;en");
        assert_eq!(array_field(r"a\b;c"), r"a\\b;c");
    }

    #[test]
    fn a_line_splits_at_the_separator_after_the_operation() {
        let l = parse_line(
            r#"{"messageIdContent":7,"x":"a|b"}|{"messageContent":"c|d","messageCreationDate":3}"#,
            9,
        )
        .unwrap();
        assert_eq!(l.ty, OpType::Short(4));
        assert_eq!(l.number, 9);
        assert_eq!(l.expected["messageContent"], "c|d");
        assert!(parse_line(r#"{"nothing":1}|"-1""#, 1).is_err());
    }

    #[test]
    fn updates_are_deduced_from_their_keys() {
        let ty =
            |s: &str| deduce(serde_json::from_str::<J>(s).unwrap().as_object().unwrap()).unwrap();
        assert_eq!(
            ty(r#"{"personId":1,"postId":2,"creationDate":3}"#),
            OpType::Update(2)
        );
        assert_eq!(
            ty(r#"{"personId":1,"commentId":2,"creationDate":3}"#),
            OpType::Update(3)
        );
        assert_eq!(
            ty(r#"{"commentId":1,"replyToPostId":2}"#),
            OpType::Update(7)
        );
        assert_eq!(
            ty(r#"{"postId":1,"imageFile":"","forumId":2}"#),
            OpType::Update(6)
        );
        assert_eq!(ty(r#"{"person1Id":1,"person2Id":2}"#), OpType::Update(8));
        assert_eq!(
            ty(r#"{"person1IdQ13StartNode":1,"person2IdQ13EndNode":2}"#),
            OpType::Complex(13)
        );
        assert_eq!(
            ty(r#"{"personIdQ12":1,"tagClassName":"x","limit":20}"#),
            OpType::Complex(12)
        );
        assert_eq!(
            ty(r#"{"person1IdQ14StartNode":1,"person2IdQ14EndNode":2}"#),
            OpType::Complex(14)
        );
        assert_eq!(ty(r#"{"messageForumId":1}"#), OpType::Short(6));
    }

    #[test]
    fn ic3_and_ic4_get_the_end_of_their_window() {
        let op: J = serde_json::from_str(
            r#"{"personIdQ4":5,"startDate":1000,"durationDays":2,"limit":10}"#,
        )
        .unwrap();
        let p = params_of(OpType::Complex(4), op.as_object().unwrap()).unwrap();
        assert_eq!(p["endDate"], Value::Int(1000 + 2 * DAY_MS));
        assert_eq!(p["personId"], Value::Int(5));
    }

    #[test]
    fn comparison_follows_the_drivers_equality() {
        let spec = read_spec(OpType::Complex(7)).unwrap();
        let columns: Vec<String> = spec.fields.iter().map(|f| f.column.to_owned()).collect();
        let row = |lat: i64| {
            vec![
                Value::Int(1),
                Value::String(Arc::from("A")),
                Value::String(Arc::from("B")),
                Value::Int(10),
                Value::Int(2),
                Value::String(Arc::from("c")),
                Value::Int(lat),
                Value::Bool(true),
            ]
        };
        let expected: J = serde_json::from_str(
            r#"[{"personId":1,"personFirstName":"A","personLastName":"B","likeCreationDate":10,
                "messageId":2,"messageContent":"c","minutesLatency":5,"isNew":true}]"#,
        )
        .unwrap();
        assert!(compare(&spec, &columns, &[row(6)], &expected).is_ok());
        assert!(compare(&spec, &columns, &[row(7)], &expected).is_err());
        assert!(compare(&spec, &columns, &[], &expected).is_err());
        let ic13 = read_spec(OpType::Complex(13)).unwrap();
        let cols = vec!["shortestPathLength".to_owned()];
        let e: J = serde_json::from_str(r#"{"shortestPathLength":3}"#).unwrap();
        assert!(compare(&ic13, &cols, &[vec![Value::Float(3.0)]], &e).is_ok());
        assert!(compare(&ic13, &cols, &[vec![Value::Float(3.5)]], &e).is_err());
    }

    /// rmp #206: the list, organisation and float kinds, and IC14's rows
    /// as a set with the weights in order, as the driver compares them.
    #[test]
    fn list_and_set_comparison_follows_the_drivers_equality() {
        let s = |x: &str| Value::String(Arc::from(x));
        let list = |v: Vec<Value>| Value::List(v.into());
        let j = |t: &str| serde_json::from_str::<J>(t).unwrap();
        // TextSet: same length and set; NULL is the empty list.
        let names = list(vec![s("b"), s("a")]);
        assert!(same(Kind::TextSet, &names, &j(r#"["a","b"]"#)));
        assert!(!same(Kind::TextSet, &names, &j(r#"["a","b","b"]"#)));
        assert!(!same(Kind::TextSet, &names, &j(r#"["a","c"]"#)));
        assert!(same(Kind::TextSet, &Value::Null, &j("[]")));
        // OrgSet: [name, year, place] lists against objects.
        let orgs = list(vec![
            list(vec![s("U2"), Value::Int(2001), s("P2")]),
            list(vec![s("U1"), Value::Int(2000), s("P1")]),
        ]);
        let want = j(r#"[{"organizationName":"U1","year":2000,"placeName":"P1"},
                         {"organizationName":"U2","year":2001,"placeName":"P2"}]"#);
        assert!(same(Kind::OrgSet, &orgs, &want));
        let other = j(r#"[{"organizationName":"U1","year":2000,"placeName":"P1"},
                          {"organizationName":"U2","year":2002,"placeName":"P2"}]"#);
        assert!(!same(Kind::OrgSet, &orgs, &other));
        assert!(same(Kind::OrgSet, &list(Vec::new()), &j("[]")));
        // IntList: in order.
        let path = list(vec![Value::Int(1), Value::Int(2)]);
        assert!(same(Kind::IntList, &path, &j("[1,2]")));
        assert!(!same(Kind::IntList, &path, &j("[2,1]")));
        // Float: 10 decimal places, rounded up.
        assert!(same(Kind::Float, &Value::Float(18.5), &j("18.5")));
        assert!(same(Kind::Float, &Value::Int(3), &j("3.0")));
        assert!(!same(Kind::Float, &Value::Float(18.0), &j("18.5")));
        // IC14: paths of equal weight in any order; weights in order.
        let ic14 = read_spec(OpType::Complex(14)).unwrap();
        let cols = vec!["personIdsInPath".to_owned(), "pathWeight".to_owned()];
        let row = |a: i64, w: f64| vec![list(vec![Value::Int(1), Value::Int(a)]), Value::Float(w)];
        let e = j(r#"[{"personIdsInPath":[1,2],"pathWeight":2.0},
                      {"personIdsInPath":[1,3],"pathWeight":1.0},
                      {"personIdsInPath":[1,4],"pathWeight":1.0}]"#);
        let ok = [row(2, 2.0), row(4, 1.0), row(3, 1.0)];
        assert!(compare(&ic14, &cols, &ok, &e).is_ok());
        let unsorted = [row(4, 1.0), row(2, 2.0), row(3, 1.0)];
        assert!(compare(&ic14, &cols, &unsorted, &e).is_err());
        let wrong = [row(2, 2.0), row(4, 1.0), row(5, 1.0)];
        assert!(compare(&ic14, &cols, &wrong, &e).is_err());
        // Every other list result compares in order.
        let is2 = read_spec(OpType::Short(2)).unwrap();
        assert!(is2.set_ordered_by.is_none());
    }

    #[test]
    fn organisation_elements_become_two_parameters() {
        let base = Parameters::new();
        let j: J = serde_json::from_str(r#"{"organizationId":9,"year":2001}"#).unwrap();
        let p = element_params(&base, Element::Organisation("classYear"), &j).unwrap();
        assert_eq!(p["organisationId"], Value::Int(9));
        assert_eq!(p["classYear"], Value::Int(2001));
    }
}
