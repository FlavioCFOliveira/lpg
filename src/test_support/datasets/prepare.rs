//! Parallel preparation of a dataset (TS-30 Datasets, Parallel
//! preparation): decompression and conversion of each source file to lpg's
//! CSV import format (TS-26), one job per source file on a thread pool;
//! the outputs are cached by the source's checksum and reused; the merge
//! is deterministic.
//!
//! - **Converters.** A [`Converter`] turns one source file into rows of
//!   its [`Table`]s, each a CSV node file (labels per file, Neo4j's
//!   `--nodes=Label=file`) or edge file (one edge type per file). The
//!   converters of the datasets come with rmp #109, #110 and #111. A
//!   converter decompresses its own source inside its job, so the
//!   decompression runs on the pool too.
//! - **Cache.** Under `<cache>/prepared/<converter id>/`: one directory
//!   per source (`source-<checksum>`) with its rows, one per merge
//!   (`merged-<hash of the sources' checksums>`) with the CSV files, and
//!   one per partition count (`partitions-<K>`). Each is written under a
//!   temporary name and renamed into place once complete, so a reader
//!   never sees a partial one and two processes may prepare at once.
//! - **Merge.** Each table's rows are taken from the sources in their
//!   given order, sorted by key (stably) and deduplicated by key, keeping
//!   the first row of a key; a table without a key keeps every row
//!   (parallel edges), sorted. The result does not depend on the order in
//!   which the jobs finish.
//! - **Partitions** ([`Prepared::partitions`]) for the parallel ingestion:
//!   whole weakly connected components, packed into *K* parts, since the
//!   importer connects an edge only to nodes of its own request (rmp #108
//!   FINDING 1132).
//!
//! The pool is `std::thread::scope` with an atomic job counter, the shape
//! of Turso's simulator workers (Turso @ `1ce6968`, MIT) and of a Lucene
//! test's indexing threads (`index/ThreadedIndexingAndSearchingTestCase`
//! @ `3d903e3`, Apache-2.0); no crate is added.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use super::super::random::{fmix64, format_seed, murmur3};
use super::catalogue::{Checksum, DatasetFile};
use crate::ops::bulk::IdType;

/// What a table's file holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TableKind {
    /// Nodes with these labels; the first column is the `:ID` column.
    Nodes {
        /// Labels every node of the file gets.
        labels: Vec<String>,
    },
    /// Edges of this type; the first two columns are `:START_ID` and
    /// `:END_ID`.
    Edges {
        /// The edge type of every edge of the file.
        ty: String,
    },
}

/// How a table's merge removes duplicate rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dedup {
    /// Rows whose first *n* fields are equal are one record: the first
    /// one, in source order, is kept.
    Key(usize),
    /// Every row is kept (parallel edges).
    None,
}

/// One output file of a dataset, in lpg's CSV import format (TS-26).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Table {
    /// The file stem: ASCII letters, digits, `_` and `-`.
    pub(crate) name: String,
    pub(crate) kind: TableKind,
    /// The header fields (TS-26 header grammar): a node table starts with
    /// its `:ID` field (`key:ID(Space)` stores the key as property `key`),
    /// an edge table with `:START_ID(Space)` and `:END_ID(Space)`.
    pub(crate) header: Vec<String>,
    pub(crate) dedup: Dedup,
}

/// The rows a conversion produces, by table index.
#[derive(Debug, Default)]
pub(crate) struct Rows {
    widths: Vec<usize>,
    tables: Vec<Vec<Vec<String>>>,
}

impl Rows {
    fn new(tables: &[Table]) -> Rows {
        Rows {
            widths: tables.iter().map(|t| t.header.len()).collect(),
            tables: vec![Vec::new(); tables.len()],
        }
    }

    /// Adds `row` to table `table`.
    ///
    /// # Panics
    ///
    /// If `row` does not have one field per header field of the table.
    pub(crate) fn push(&mut self, table: usize, row: Vec<String>) {
        assert_eq!(
            row.len(),
            self.widths[table],
            "a row of table {table} has {} fields, its header {}",
            row.len(),
            self.widths[table]
        );
        self.tables[table].push(row);
    }
}

/// Converts the source files of one dataset.
pub(crate) trait Converter: Sync {
    /// Names the converter and the version of its output; change it
    /// whenever the output changes, so cached outputs are not reused.
    /// ASCII letters, digits, `_`, `-` and `.`.
    fn id(&self) -> String;

    /// The output tables, the same for every source.
    fn tables(&self) -> Vec<Table>;

    /// The type of the `:ID` values (TS-26 `--id-type`).
    fn id_type(&self) -> IdType {
        IdType::String
    }

    /// Converts `source`, decompressing it if needed, into `out`.
    ///
    /// # Errors
    ///
    /// A message naming the source and the record that cannot be read.
    fn convert(&self, source: &Path, out: &mut Rows) -> Result<(), String>;
}

/// A source file of a preparation.
#[derive(Debug, Clone)]
pub(crate) struct Source {
    pub(crate) path: PathBuf,
    /// Its cache key: the catalogue checksum, or a content hash for a
    /// generated source.
    pub(crate) key: String,
    /// The checksum its content is checked against before its conversion,
    /// for a catalogue file.
    pub(crate) checksum: Option<Checksum>,
}

impl From<&DatasetFile> for Source {
    fn from(f: &DatasetFile) -> Source {
        Source {
            path: f.path.clone(),
            key: f.entry.checksum.to_string(),
            checksum: Some(f.entry.checksum.clone()),
        }
    }
}

/// A set of CSV files of a dataset's tables, one per table with rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CsvSet {
    /// The directory of the files `<table name>.csv`.
    pub(crate) dir: PathBuf,
    /// The rows of each table; a table without rows has no file.
    pub(crate) rows: Vec<u64>,
}

impl CsvSet {
    /// The number of rows of all tables.
    #[must_use]
    pub(crate) fn total(&self) -> u64 {
        self.rows.iter().sum()
    }
}

/// A prepared dataset: its tables and their merged CSV files.
#[derive(Debug, Clone)]
pub(crate) struct Prepared {
    pub(crate) tables: Vec<Table>,
    pub(crate) id_type: IdType,
    pub(crate) merged: CsvSet,
    /// Sources converted by this call; the others came from the cache.
    pub(crate) converted: usize,
    /// Whether the merged files came from the cache.
    pub(crate) merge_reused: bool,
}

/// A file or directory name made of `text`: `:` and `/` replaced.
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

/// A unique temporary sibling of `dir`.
fn temp_sibling(dir: &Path) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = dir
        .file_name()
        .expect("a named directory")
        .to_string_lossy();
    dir.with_file_name(format!(".{name}.tmp-{}-{n}", std::process::id()))
}

fn io(what: &str, path: &Path, e: impl std::fmt::Display) -> String {
    format!("{what} {}: {e}", path.display())
}

/// Makes `dir` by `fill` into a temporary directory and a rename; when
/// `dir` exists it is left as it is and `fill` is not called. Returns
/// whether `dir` existed.
fn build_dir(dir: &Path, fill: impl FnOnce(&Path) -> Result<(), String>) -> Result<bool, String> {
    if dir.is_dir() {
        return Ok(true);
    }
    let parent = dir.parent().expect("a parent directory");
    std::fs::create_dir_all(parent).map_err(|e| io("create", parent, e))?;
    let tmp = temp_sibling(dir);
    std::fs::create_dir(&tmp).map_err(|e| io("create", &tmp, e))?;
    if let Err(e) = fill(&tmp) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, dir) {
        let _ = std::fs::remove_dir_all(&tmp);
        // Another process completed it first.
        if !dir.is_dir() {
            return Err(io("rename into", dir, e));
        }
    }
    Ok(false)
}

/// Writes `rows` to `path` as CSV, after `header` when given.
fn write_csv(path: &Path, header: Option<&[String]>, rows: &[&Vec<String>]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| io("create", path, e))?;
    let mut w = csv::Writer::from_writer(std::io::BufWriter::new(file));
    if let Some(h) = header {
        w.write_record(h).map_err(|e| io("write", path, e))?;
    }
    for r in rows {
        w.write_record(*r).map_err(|e| io("write", path, e))?;
    }
    let mut inner = w.into_inner().map_err(|e| io("write", path, e))?;
    inner.flush().map_err(|e| io("write", path, e))
}

/// The rows of the CSV file `path`, without its header when `header`.
fn read_csv(path: &Path, header: bool) -> Result<Vec<Vec<String>>, String> {
    let mut r = csv::ReaderBuilder::new()
        .has_headers(header)
        .flexible(false)
        .from_path(path)
        .map_err(|e| io("open", path, e))?;
    r.records()
        .map(|rec| {
            rec.map(|rec| rec.iter().map(str::to_owned).collect())
                .map_err(|e| io("read", path, e))
        })
        .collect()
}

/// The row counts of a [`CsvSet`] directory, from its `ROWS` file.
fn read_rows(dir: &Path) -> Result<Vec<u64>, String> {
    let path = dir.join("ROWS");
    let text = std::fs::read_to_string(&path).map_err(|e| io("read", &path, e))?;
    text.lines()
        .map(|l| l.parse().map_err(|e| io("parse", &path, e)))
        .collect()
}

fn write_rows(dir: &Path, rows: &[u64]) -> Result<(), String> {
    let path = dir.join("ROWS");
    let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
    std::fs::write(&path, text).map_err(|e| io("write", &path, e))
}

/// Checks the converter's tables: valid, unique names and the leading ID
/// fields of each kind.
fn check_tables(tables: &[Table]) -> Result<(), String> {
    for (i, t) in tables.iter().enumerate() {
        let plain = !t.name.is_empty()
            && t.name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !plain || tables[..i].iter().any(|u| u.name == t.name) {
            return Err(format!("table name {:?} is not plain and unique", t.name));
        }
        let leading_ok = match &t.kind {
            TableKind::Nodes { .. } => t
                .header
                .first()
                .is_some_and(|h| id_space(h, ":ID").is_some()),
            TableKind::Edges { .. } => {
                t.header.len() >= 2
                    && id_space(&t.header[0], ":START_ID").is_some()
                    && id_space(&t.header[1], ":END_ID").is_some()
            }
        };
        if !leading_ok {
            return Err(format!(
                "table {} does not start with its ID fields: {:?}",
                t.name, t.header
            ));
        }
        if let Dedup::Key(n) = t.dedup
            && (n == 0 || n > t.header.len())
        {
            return Err(format!("table {} has a key of {n} fields", t.name));
        }
    }
    Ok(())
}

/// The ID space of header field `field` of kind `kind` (`:ID`,
/// `:START_ID`, `:END_ID`): `""` for the global space; `None` if the
/// field is not of that kind.
fn id_space<'a>(field: &'a str, kind: &str) -> Option<&'a str> {
    let at = field.find(kind)?;
    let rest = &field[at + kind.len()..];
    if rest.is_empty() {
        return Some("");
    }
    rest.strip_prefix('(')?.strip_suffix(')')
}

/// Prepares `sources` with `converter` in `cache`, on a pool of as many
/// threads as the machine has, at most one per source.
///
/// # Errors
///
/// A message naming the source or file that failed.
pub(crate) fn prepare(
    cache: &Path,
    converter: &dyn Converter,
    sources: &[Source],
) -> Result<Prepared, String> {
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    prepare_with(cache, converter, sources, cpus)
}

/// [`prepare`] on at most `workers` threads.
///
/// # Errors
///
/// As [`prepare`].
///
/// # Panics
///
/// If a converter's job panics: the panic is raised again here.
pub(crate) fn prepare_with(
    cache: &Path,
    converter: &dyn Converter,
    sources: &[Source],
    workers: usize,
) -> Result<Prepared, String> {
    assert!(!sources.is_empty(), "a preparation needs a source");
    let tables = converter.tables();
    check_tables(&tables)?;
    let root = cache.join("prepared").join(safe(&converter.id()));
    let part_dirs: Vec<PathBuf> = sources
        .iter()
        .map(|s| root.join(format!("source-{}", safe(&s.key))))
        .collect();

    // One job per source; each converts only a source not in the cache.
    let next = AtomicUsize::new(0);
    let converted = AtomicUsize::new(0);
    let errors = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers.clamp(1, sources.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(source) = sources.get(i) else { break };
                    let r = build_dir(&part_dirs[i], |tmp| {
                        if let Some(c) = &source.checksum {
                            c.verify(&source.path)?;
                        }
                        let mut rows = Rows::new(&tables);
                        converter.convert(&source.path, &mut rows)?;
                        let counts: Vec<u64> = rows.tables.iter().map(|t| t.len() as u64).collect();
                        for (t, table_rows) in rows.tables.iter().enumerate() {
                            let refs: Vec<&Vec<String>> = table_rows.iter().collect();
                            write_csv(&tmp.join(format!("t{t}.csv")), None, &refs)?;
                        }
                        write_rows(tmp, &counts)
                    });
                    match r {
                        Ok(true) => {}
                        Ok(false) => {
                            converted.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => errors
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(format!("{}: {e}", source.path.display())),
                    }
                }
            });
        }
    });
    let errors = errors.into_inner().unwrap_or_else(PoisonError::into_inner);
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }

    // The merge, keyed by the sources' checksums in their order.
    let keys: String = sources.iter().map(|s| format!("{}\n", s.key)).collect();
    let merged_dir = root.join(format!(
        "merged-{}",
        format_seed(fmix64(murmur3(keys.as_bytes())))
    ));
    let reused = build_dir(&merged_dir, |tmp| {
        let mut counts = Vec::with_capacity(tables.len());
        for (t, table) in tables.iter().enumerate() {
            let mut rows = Vec::new();
            for dir in &part_dirs {
                rows.extend(read_csv(&dir.join(format!("t{t}.csv")), false)?);
            }
            match table.dedup {
                Dedup::Key(n) => {
                    rows.sort_by(|a, b| a[..n].cmp(&b[..n]));
                    rows.dedup_by(|later, first| later[..n] == first[..n]);
                }
                Dedup::None => rows.sort_unstable(),
            }
            counts.push(rows.len() as u64);
            if !rows.is_empty() {
                let refs: Vec<&Vec<String>> = rows.iter().collect();
                write_csv(
                    &tmp.join(format!("{}.csv", table.name)),
                    Some(&table.header),
                    &refs,
                )?;
            }
        }
        write_rows(tmp, &counts)
    })?;
    let rows = read_rows(&merged_dir)?;
    Ok(Prepared {
        id_type: converter.id_type(),
        merged: CsvSet {
            dir: merged_dir,
            rows,
        },
        tables,
        converted: converted.into_inner(),
        merge_reused: reused,
    })
}

/// A union-find over node indexes with path halving; the smaller root
/// becomes the parent.
struct Components {
    parent: Vec<usize>,
}

impl Components {
    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            // The smaller root wins, so the roots do not depend on the
            // order of the unions' arguments.
            let (lo, hi) = if a < b { (a, b) } else { (b, a) };
            self.parent[hi] = lo;
        }
    }
}

impl Prepared {
    /// The merged files split into at most `k` parts of whole weakly
    /// connected components, for `k` concurrent transactional imports
    /// (TS-30 Datasets, Parallel path). The importer connects an edge only
    /// to the nodes of its own request (TS-26, FR-IMP-005), so each part
    /// holds its nodes and every edge between them. Components are placed
    /// largest first, each into the part with the fewest rows so far (the
    /// first such part on a tie); a part left empty is dropped, so fewer
    /// than `k` parts come back when the graph has fewer components. An
    /// edge whose endpoint is in no node file goes with its other
    /// endpoint, or to the first part, where the import reports it as
    /// either path would. Cached in `partitions-<k>` beside the merged
    /// files.
    ///
    /// # Errors
    ///
    /// A message naming the file that cannot be read or written.
    ///
    /// # Panics
    ///
    /// If `k` is 0.
    pub(crate) fn partitions(&self, k: usize) -> Result<Vec<CsvSet>, String> {
        assert!(k > 0, "at least one partition");
        let dir = self.merged.dir.join(format!("partitions-{k}"));
        build_dir(&dir, |tmp| self.write_partitions(k, tmp))?;
        let mut out = Vec::new();
        for p in 0..k {
            let pdir = dir.join(format!("p{p}"));
            if pdir.is_dir() {
                out.push(CsvSet {
                    rows: read_rows(&pdir)?,
                    dir: pdir,
                });
            }
        }
        Ok(out)
    }

    fn write_partitions(&self, k: usize, tmp: &Path) -> Result<(), String> {
        // Every table's rows, from the merged files.
        let mut rows: Vec<Vec<Vec<String>>> = Vec::with_capacity(self.tables.len());
        for (t, table) in self.tables.iter().enumerate() {
            rows.push(if self.merged.rows[t] == 0 {
                Vec::new()
            } else {
                read_csv(&self.merged.dir.join(format!("{}.csv", table.name)), true)?
            });
        }
        // Node indexes by (ID space, ID), in table and row order.
        let mut index: HashMap<(String, String), usize> = HashMap::new();
        let mut node_of: Vec<Vec<usize>> = vec![Vec::new(); self.tables.len()];
        for (t, table) in self.tables.iter().enumerate() {
            if let TableKind::Nodes { .. } = table.kind {
                let space = id_space(&table.header[0], ":ID")
                    .expect("checked")
                    .to_owned();
                for r in &rows[t] {
                    let n = index.len();
                    let i = *index.entry((space.clone(), r[0].clone())).or_insert(n);
                    node_of[t].push(i);
                }
            }
        }
        let mut c = Components {
            parent: (0..index.len()).collect(),
        };
        // The endpoints of each edge, by table and row.
        let mut ends: Vec<Vec<(Option<usize>, Option<usize>)>> =
            vec![Vec::new(); self.tables.len()];
        for (t, table) in self.tables.iter().enumerate() {
            if let TableKind::Edges { .. } = table.kind {
                let s = id_space(&table.header[0], ":START_ID")
                    .expect("checked")
                    .to_owned();
                let e = id_space(&table.header[1], ":END_ID")
                    .expect("checked")
                    .to_owned();
                for r in &rows[t] {
                    let a = index.get(&(s.clone(), r[0].clone())).copied();
                    let b = index.get(&(e.clone(), r[1].clone())).copied();
                    if let (Some(a), Some(b)) = (a, b) {
                        c.union(a, b);
                    }
                    ends[t].push((a, b));
                }
            }
        }
        // Component weights: its nodes and edges; edges without a known
        // endpoint form the last group.
        let orphan = index.len();
        let mut weight: HashMap<usize, u64> = HashMap::new();
        for root in (0..index.len()).map(|i| c.find(i)) {
            *weight.entry(root).or_default() += 1;
        }
        let group = |c: &mut Components, (a, b): (Option<usize>, Option<usize>)| {
            a.or(b).map_or(orphan, |x| c.find(x))
        };
        for &end in ends.iter().flatten() {
            let g = group(&mut c, end);
            *weight.entry(g).or_default() += 1;
        }
        let mut groups: Vec<(u64, usize)> = weight.into_iter().map(|(g, w)| (w, g)).collect();
        groups.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut load = vec![0u64; k];
        let mut part_of: HashMap<usize, usize> = HashMap::new();
        for (w, g) in groups {
            let p = (0..k).min_by_key(|&p| (load[p], p)).expect("k > 0");
            load[p] += w;
            part_of.insert(g, p);
        }
        // Each part's files.
        for p in 0..k {
            let mut counts = Vec::with_capacity(self.tables.len());
            let pdir = tmp.join(format!("p{p}"));
            let mut made = false;
            for (t, table) in self.tables.iter().enumerate() {
                let mine: Vec<&Vec<String>> = match table.kind {
                    TableKind::Nodes { .. } => rows[t]
                        .iter()
                        .zip(&node_of[t])
                        .filter(|&(_, &i)| part_of[&c.find(i)] == p)
                        .map(|(r, _)| r)
                        .collect(),
                    TableKind::Edges { .. } => rows[t]
                        .iter()
                        .zip(&ends[t])
                        .filter(|&(_, &end)| part_of[&group(&mut c, end)] == p)
                        .map(|(r, _)| r)
                        .collect(),
                };
                counts.push(mine.len() as u64);
                if mine.is_empty() {
                    continue;
                }
                if !made {
                    std::fs::create_dir(&pdir).map_err(|e| io("create", &pdir, e))?;
                    made = true;
                }
                write_csv(
                    &pdir.join(format!("{}.csv", table.name)),
                    Some(&table.header),
                    &mine,
                )?;
            }
            if made {
                write_rows(&pdir, &counts)?;
            }
        }
        Ok(())
    }
}
