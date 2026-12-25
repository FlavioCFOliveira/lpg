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
//!   the first row of a key ([`Dedup::Key`]) or the row of the latest
//!   source, ties to the smallest row ([`Dedup::Latest`]); a table without
//!   a key keeps every row (parallel edges), sorted. A converter may ask
//!   the merge to drop the edge rows whose endpoint is no merged node
//!   ([`Converter::drop_dangling`]); the dropped rows are counted. The
//!   result does not depend on the order in which the jobs finish.
//! - **Streaming.** A conversion writes its rows to its files as it
//!   produces them ([`Rows::push`]), so a job holds one record at a time.
//!   The merge is an external merge sort ([`SortLimits`]): each table's
//!   rows are cut into sorted runs of a bounded size, spilled to files
//!   when there is more than one run, and merged by a k-way merge, at
//!   most [`SortLimits::fan_in`] runs at once, in as many passes as
//!   needed; the deduplication and the output are streamed. Every row
//!   carries its source and its position in its source as the last sort
//!   keys, so the order is total and equals the stable sort of the whole
//!   table. Only the node identifiers that `drop_dangling` checks are
//!   held for the whole merge. The node partitions are written in one
//!   streaming pass.
//! - **Node partitions** ([`Prepared::node_partitions`]) for the parallel
//!   ingestion: the node rows split into *K* balanced, disjoint parts. The
//!   edges are not partitioned into files: the importer connects an edge
//!   only to nodes of its own request (rmp #108 FINDING 1132), so the
//!   parallel path creates them by GQL once the nodes are committed
//!   ([`super::ingest`]).
//!
//! The pool is `std::thread::scope` with an atomic job counter, the shape
//! of Turso's simulator workers (Turso @ `1ce6968`, MIT) and of a Lucene
//! test's indexing threads (`index/ThreadedIndexingAndSearchingTestCase`
//! @ `3d903e3`, Apache-2.0); no crate is added.
//!
//! The external merge follows the shared pattern of PostgreSQL's
//! `tuplesort.c` (@ `71e406c`: runs sorted in memory up to a memory
//! budget, a heap of the front row of each run, a bounded merge order
//! `MINORDER`..`MAXORDER`, the whole sort in memory when it fits) and of
//! Lucene's `util/OfflineSorter.java` (@ `3d903e3`: bounded RAM buffer,
//! at most `maxTempFiles` partitions merged at once by a priority queue,
//! merged inputs deleted); it is written here, no code is copied
//! (rmp #109 DECISION).

use std::collections::{BTreeMap, HashMap, HashSet};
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
    /// Rows whose first *n* fields are equal are one record: the row of
    /// the latest source is kept, and among that source's rows the
    /// smallest (field by field). Sources are given in time order, so
    /// the latest record wins (rmp #109: latest year wins, ties by
    /// smallest text).
    Latest(usize),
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

/// The rows a conversion produces, by table index, written to the job's
/// files `t<table>.csv` as they come, so that a job holds no table in
/// memory.
pub(crate) struct Rows {
    widths: Vec<usize>,
    writers: Vec<csv::Writer<std::io::BufWriter<std::fs::File>>>,
    counts: Vec<u64>,
    /// The first write error; [`Rows::finish`] reports it.
    error: Option<String>,
}

impl Rows {
    /// The rows of `tables`, written under `dir`.
    fn create(dir: &Path, tables: &[Table]) -> Result<Rows, String> {
        let mut writers = Vec::with_capacity(tables.len());
        for t in 0..tables.len() {
            let path = dir.join(format!("t{t}.csv"));
            let file = std::fs::File::create(&path).map_err(|e| io("create", &path, e))?;
            writers.push(csv::Writer::from_writer(std::io::BufWriter::new(file)));
        }
        Ok(Rows {
            widths: tables.iter().map(|t| t.header.len()).collect(),
            writers,
            counts: vec![0; tables.len()],
            error: None,
        })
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
        if self.error.is_none()
            && let Err(e) = self.writers[table].write_record(&row)
        {
            self.error = Some(format!("write table {table}: {e}"));
        }
        self.counts[table] += 1;
    }

    /// Flushes the files; returns the row count of each table.
    fn finish(self) -> Result<Vec<u64>, String> {
        if let Some(e) = self.error {
            return Err(e);
        }
        for (t, w) in self.writers.into_iter().enumerate() {
            let mut inner = w
                .into_inner()
                .map_err(|e| format!("write table {t}: {e}"))?;
            inner.flush().map_err(|e| format!("write table {t}: {e}"))?;
        }
        Ok(self.counts)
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

    /// Whether the merge drops each edge row whose start or end identifier
    /// is no merged node of its ID space (counted in
    /// [`Prepared::dropped`]), instead of keeping it for the importer to
    /// refuse. For a dataset whose files refer to records of other files
    /// that may be absent (rmp #109: announcements a contract cites).
    fn drop_dangling(&self) -> bool {
        false
    }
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
    /// The edge rows the merge dropped per table, for an endpoint that is
    /// no merged node ([`Converter::drop_dangling`]).
    pub(crate) dropped: Vec<u64>,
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

/// The directory name of the source `key`. A long one, such as a path in an
/// archive, is cut and ends with the hash of the whole key: a file system
/// takes 255 bytes, and [`temp_sibling`] adds to them.
fn source_name(key: &str) -> String {
    const MOST: usize = 160;
    let mut name = format!("source-{}", safe(key));
    if name.len() > MOST {
        let hash = format_seed(fmix64(murmur3(key.as_bytes())));
        // Only ASCII is left in a safe name.
        name.truncate(MOST);
        name = format!("{name}-{hash}");
    }
    name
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

/// A CSV writer of the file `path`, as every output file of the
/// preparation is written.
fn csv_writer(path: &Path) -> Result<csv::Writer<std::io::BufWriter<std::fs::File>>, String> {
    let file = std::fs::File::create(path).map_err(|e| io("create", path, e))?;
    Ok(csv::Writer::from_writer(std::io::BufWriter::new(file)))
}

/// Flushes the CSV writer `w` of the file `path`.
fn finish_csv(
    w: csv::Writer<std::io::BufWriter<std::fs::File>>,
    path: &Path,
) -> Result<(), String> {
    let mut inner = w.into_inner().map_err(|e| io("write", path, e))?;
    inner.flush().map_err(|e| io("write", path, e))
}

/// A CSV reader of the file `path`, skipping its header when `header`;
/// every record must have the width of the first.
fn csv_reader(path: &Path, header: bool) -> Result<csv::Reader<std::fs::File>, String> {
    csv::ReaderBuilder::new()
        .has_headers(header)
        .flexible(false)
        .from_path(path)
        .map_err(|e| io("open", path, e))
}

/// Calls `f` with each record of the CSV file `path`, after its header
/// when `header`, one record in memory at a time.
fn each_record(
    path: &Path,
    header: bool,
    mut f: impl FnMut(&csv::StringRecord) -> Result<(), String>,
) -> Result<(), String> {
    let mut r = csv_reader(path, header)?;
    let mut rec = csv::StringRecord::new();
    while r.read_record(&mut rec).map_err(|e| io("read", path, e))? {
        f(&rec)?;
    }
    Ok(())
}

/// The row counts of a [`CsvSet`] directory, from its `ROWS` file.
fn read_rows(dir: &Path) -> Result<Vec<u64>, String> {
    let path = dir.join("ROWS");
    let text = std::fs::read_to_string(&path).map_err(|e| io("read", &path, e))?;
    text.lines()
        .map(|l| l.parse().map_err(|e| io("parse", &path, e)))
        .collect()
}

/// The dropped edge rows of a merged directory, from its `DROPPED` file.
fn read_dropped(dir: &Path, tables: usize) -> Result<Vec<u64>, String> {
    let path = dir.join("DROPPED");
    if !path.exists() {
        return Ok(vec![0; tables]);
    }
    let text = std::fs::read_to_string(&path).map_err(|e| io("read", &path, e))?;
    text.lines()
        .map(|l| l.parse().map_err(|e| io("parse", &path, e)))
        .collect()
}

fn write_rows(dir: &Path, rows: &[u64]) -> Result<(), String> {
    write_counts(dir, "ROWS", rows)
}

fn write_counts(dir: &Path, name: &str, rows: &[u64]) -> Result<(), String> {
    let path = dir.join(name);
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
        if let Dedup::Key(n) | Dedup::Latest(n) = t.dedup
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
pub(super) fn id_space<'a>(field: &'a str, kind: &str) -> Option<&'a str> {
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
        .map(|s| root.join(source_name(&s.key)))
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
                        let mut rows = Rows::create(tmp, &tables)?;
                        converter.convert(&source.path, &mut rows)?;
                        write_rows(tmp, &rows.finish()?)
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
        merge(
            tmp,
            &tables,
            &part_dirs,
            converter.drop_dangling(),
            SortLimits::DEFAULT,
        )
    })?;
    let rows = read_rows(&merged_dir)?;
    Ok(Prepared {
        id_type: converter.id_type(),
        dropped: read_dropped(&merged_dir, tables.len())?,
        merged: CsvSet {
            dir: merged_dir,
            rows,
        },
        tables,
        converted: converted.into_inner(),
        merge_reused: reused,
    })
}

/// The memory and file bounds of the external merge (module
/// documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SortLimits {
    /// The most estimated heap bytes of the rows of one in-memory run
    /// ([`row_weight`]); a table that fits is sorted without a file.
    pub(crate) run_bytes: usize,
    /// The most runs one merge pass reads at once; at least 2.
    pub(crate) fan_in: usize,
}

impl SortLimits {
    /// Runs of 64 MiB of rows, merged 64 at a time: one table's merge
    /// holds one run, or one buffered reader per merged run and one row of
    /// each. PostgreSQL bounds its merge order to 6..500
    /// (`tuplesort.c` `MINORDER`, `MAXORDER`), Lucene's `OfflineSorter`
    /// to 10 temporary files (`MAX_TEMPFILES`).
    pub(crate) const DEFAULT: SortLimits = SortLimits {
        run_bytes: 64 << 20,
        fan_in: 64,
    };
}

/// A row of a table's merge with its source and its position in that
/// source, the last sort keys.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Tagged {
    source: u32,
    seq: u64,
    row: Vec<String>,
}

/// The estimated heap bytes of a [`Tagged`] row in a run: the element,
/// and per field its `String`, its bytes and an allocator overhead.
fn row_weight(row: &[String]) -> usize {
    const ALLOCATION: usize = 16;
    std::mem::size_of::<Tagged>()
        + ALLOCATION
        + row
            .iter()
            .map(|f| std::mem::size_of::<String>() + ALLOCATION + f.len())
            .sum::<usize>()
}

/// The merge order of a table: by key, the rule of `dedup` (module
/// documentation), then by source and position. The order is total, so
/// any sort of the rows by it, and any merge of runs sorted by it, gives
/// the stable sort of the table in source order.
fn merge_order(dedup: Dedup, a: &Tagged, b: &Tagged) -> std::cmp::Ordering {
    let input = || a.source.cmp(&b.source).then(a.seq.cmp(&b.seq));
    match dedup {
        Dedup::Key(n) => a.row[..n].cmp(&b.row[..n]).then_with(input),
        Dedup::Latest(n) => a.row[..n]
            .cmp(&b.row[..n])
            .then(b.source.cmp(&a.source))
            .then_with(|| a.row.cmp(&b.row))
            .then_with(input),
        Dedup::None => a.row.cmp(&b.row).then_with(input),
    }
}

/// The external sort of one table's rows (module documentation): rows
/// are buffered up to [`SortLimits::run_bytes`], then sorted and written
/// to a run file in `dir`, created on the first spill.
struct ExternalSort<'a> {
    dedup: Dedup,
    limits: SortLimits,
    dir: &'a Path,
    buffer: Vec<Tagged>,
    bytes: usize,
    runs: Vec<PathBuf>,
    next_run: usize,
}

impl<'a> ExternalSort<'a> {
    fn new(dedup: Dedup, limits: SortLimits, dir: &'a Path) -> ExternalSort<'a> {
        assert!(limits.fan_in >= 2, "a merge reads at least two runs");
        ExternalSort {
            dedup,
            limits,
            dir,
            buffer: Vec::new(),
            bytes: 0,
            runs: Vec::new(),
            next_run: 0,
        }
    }

    fn push(&mut self, t: Tagged) -> Result<(), String> {
        self.bytes += row_weight(&t.row);
        self.buffer.push(t);
        if self.bytes >= self.limits.run_bytes {
            self.spill()?;
        }
        Ok(())
    }

    fn new_run(&mut self) -> Result<PathBuf, String> {
        if self.next_run == 0 {
            std::fs::create_dir(self.dir).map_err(|e| io("create", self.dir, e))?;
        }
        let path = self.dir.join(format!("run-{}.csv", self.next_run));
        self.next_run += 1;
        Ok(path)
    }

    /// Sorts the buffer and writes it to a new run.
    fn spill(&mut self) -> Result<(), String> {
        let dedup = self.dedup;
        self.buffer
            .sort_unstable_by(|a, b| merge_order(dedup, a, b));
        let path = self.new_run()?;
        let mut w = csv_writer(&path)?;
        for t in self.buffer.drain(..) {
            write_tagged(&mut w, &t, &path)?;
        }
        finish_csv(w, &path)?;
        self.bytes = 0;
        self.runs.push(path);
        Ok(())
    }

    /// The rows in merge order: from memory if no run was spilled, else
    /// by a k-way merge of the runs, after as many passes of
    /// [`SortLimits::fan_in`] runs as leave at most that many.
    fn finish(mut self) -> Result<Sorted, String> {
        if self.runs.is_empty() {
            let dedup = self.dedup;
            self.buffer
                .sort_unstable_by(|a, b| merge_order(dedup, a, b));
            return Ok(Sorted::Memory(std::mem::take(&mut self.buffer).into_iter()));
        }
        if !self.buffer.is_empty() {
            self.spill()?;
        }
        self.buffer = Vec::new();
        while self.runs.len() > self.limits.fan_in {
            let inputs: Vec<PathBuf> = self.runs.drain(..self.limits.fan_in).collect();
            let path = self.new_run()?;
            let mut w = csv_writer(&path)?;
            for t in Merger::open(self.dedup, inputs)? {
                write_tagged(&mut w, &t?, &path)?;
            }
            finish_csv(w, &path)?;
            self.runs.push(path);
        }
        Ok(Sorted::Merge(Merger::open(
            self.dedup,
            std::mem::take(&mut self.runs),
        )?))
    }
}

/// Writes `t` to the run file `path`: its source, its position, its row.
fn write_tagged(
    w: &mut csv::Writer<std::io::BufWriter<std::fs::File>>,
    t: &Tagged,
    path: &Path,
) -> Result<(), String> {
    let (source, seq) = (t.source.to_string(), t.seq.to_string());
    let fields = [source.as_str(), seq.as_str()]
        .into_iter()
        .chain(t.row.iter().map(String::as_str));
    w.write_record(fields).map_err(|e| io("write", path, e))
}

/// The rows of a table in merge order.
enum Sorted {
    Memory(std::vec::IntoIter<Tagged>),
    Merge(Merger),
}

impl Iterator for Sorted {
    type Item = Result<Tagged, String>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Sorted::Memory(rows) => rows.next().map(Ok),
            Sorted::Merge(m) => m.next(),
        }
    }
}

/// One run file being merged; removed once the merge drops it.
struct Run {
    path: PathBuf,
    reader: csv::Reader<std::fs::File>,
    record: csv::StringRecord,
}

impl Run {
    /// The next row of the run.
    fn next(&mut self) -> Result<Option<Tagged>, String> {
        if !self
            .reader
            .read_record(&mut self.record)
            .map_err(|e| io("read", &self.path, e))?
        {
            return Ok(None);
        }
        let bad = || format!("read {}: a malformed run record", self.path.display());
        let source = self
            .record
            .get(0)
            .and_then(|s| s.parse().ok())
            .ok_or_else(bad)?;
        let seq = self
            .record
            .get(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(bad)?;
        Ok(Some(Tagged {
            source,
            seq,
            row: self.record.iter().skip(2).map(str::to_owned).collect(),
        }))
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The front row of a run in the merge heap, smallest first.
struct Head {
    dedup: Dedup,
    run: usize,
    row: Tagged,
}

impl PartialEq for Head {
    fn eq(&self, other: &Head) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Head {}

impl PartialOrd for Head {
    fn partial_cmp(&self, other: &Head) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Head {
    fn cmp(&self, other: &Head) -> std::cmp::Ordering {
        // `BinaryHeap` is a max-heap: reversed, the smallest row is on top.
        merge_order(self.dedup, &other.row, &self.row)
    }
}

/// A k-way merge of sorted runs: a heap of the front row of each run.
struct Merger {
    runs: Vec<Run>,
    heap: std::collections::BinaryHeap<Head>,
}

impl Merger {
    fn open(dedup: Dedup, paths: Vec<PathBuf>) -> Result<Merger, String> {
        let mut m = Merger {
            runs: Vec::with_capacity(paths.len()),
            heap: std::collections::BinaryHeap::with_capacity(paths.len()),
        };
        for path in paths {
            let reader = csv::ReaderBuilder::new()
                .has_headers(false)
                .flexible(false)
                .buffer_capacity(64 << 10)
                .from_path(&path)
                .map_err(|e| io("open", &path, e))?;
            m.runs.push(Run {
                path,
                reader,
                record: csv::StringRecord::new(),
            });
            let run = m.runs.len() - 1;
            if let Some(row) = m.runs[run].next()? {
                m.heap.push(Head { dedup, run, row });
            }
        }
        Ok(m)
    }
}

impl Iterator for Merger {
    type Item = Result<Tagged, String>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut top = self.heap.peek_mut()?;
        let next = match self.runs[top.run].next() {
            Ok(next) => next,
            Err(e) => return Some(Err(e)),
        };
        Some(Ok(match next {
            Some(row) => std::mem::replace(&mut top.row, row),
            None => std::collections::binary_heap::PeekMut::pop(top).row,
        }))
    }
}

/// Merges the converted rows of `part_dirs` into the CSV files of `tables`
/// in `tmp` (module documentation): node tables first, so that the
/// identifiers of every node are known when `drop_dangling` filters the
/// edge rows. Each table is sorted by an external sort within `limits`,
/// its runs in a directory under `tmp` removed when the table is done;
/// the deduplication, the filter and the output are streamed. The node
/// identifiers are held for the whole merge when `drop_dangling`.
///
/// # Errors
///
/// A message naming the file that cannot be read or written.
pub(super) fn merge(
    tmp: &Path,
    tables: &[Table],
    part_dirs: &[PathBuf],
    drop_dangling: bool,
    limits: SortLimits,
) -> Result<(), String> {
    let mut counts = vec![0u64; tables.len()];
    let mut dropped = vec![0u64; tables.len()];
    let mut ids: HashMap<String, HashSet<String>> = HashMap::new();
    let is_nodes = |t: &Table| matches!(t.kind, TableKind::Nodes { .. });
    let order = (0..tables.len())
        .filter(|&t| is_nodes(&tables[t]))
        .chain((0..tables.len()).filter(|&t| !is_nodes(&tables[t])));
    for t in order {
        let table = &tables[t];
        let spill = tmp.join(format!(".runs-t{t}"));
        let mut sorter = ExternalSort::new(table.dedup, limits, &spill);
        for (s, dir) in part_dirs.iter().enumerate() {
            let source = u32::try_from(s).expect("fewer than 2^32 sources");
            let mut seq = 0u64;
            each_record(&dir.join(format!("t{t}.csv")), false, |rec| {
                let row = rec.iter().map(str::to_owned).collect();
                seq += 1;
                sorter.push(Tagged {
                    source,
                    seq: seq - 1,
                    row,
                })
            })?;
        }
        let key = match table.dedup {
            Dedup::Key(n) | Dedup::Latest(n) => Some(n),
            Dedup::None => None,
        };
        let space =
            |kind: &str, field: usize| id_space(&table.header[field], kind).expect("checked");
        let out_path = tmp.join(format!("{}.csv", table.name));
        let mut out = None;
        // The last row of the merge order, kept or not: a row of its key
        // is a duplicate.
        let mut last: Option<Vec<String>> = None;
        for tagged in sorter.finish()? {
            let row = tagged?.row;
            if let Some(n) = key
                && last.as_ref().is_some_and(|l| l[..n] == row[..n])
            {
                continue;
            }
            let keep = if !drop_dangling {
                true
            } else if is_nodes(table) {
                ids.entry(space(":ID", 0).to_owned())
                    .or_default()
                    .insert(row[0].clone());
                true
            } else {
                let known = |space: &str, id: &str| ids.get(space).is_some_and(|s| s.contains(id));
                known(space(":START_ID", 0), &row[0]) && known(space(":END_ID", 1), &row[1])
            };
            if keep {
                if out.is_none() {
                    let mut w = csv_writer(&out_path)?;
                    w.write_record(&table.header)
                        .map_err(|e| io("write", &out_path, e))?;
                    out = Some(w);
                }
                out.as_mut()
                    .expect("created above")
                    .write_record(&row)
                    .map_err(|e| io("write", &out_path, e))?;
                counts[t] += 1;
            } else {
                dropped[t] += 1;
            }
            last = Some(row);
        }
        if let Some(w) = out {
            finish_csv(w, &out_path)?;
        }
        if spill.exists() {
            std::fs::remove_dir_all(&spill).map_err(|e| io("remove", &spill, e))?;
        }
    }
    write_counts(tmp, "DROPPED", &dropped)?;
    write_rows(tmp, &counts)
}

impl Prepared {
    /// The merged node rows split into at most `k` balanced, disjoint
    /// parts, for `k` concurrent transactional node imports (TS-30
    /// Datasets, Parallel path): the node rows of all node tables, in
    /// table and row order, cut into `k` contiguous runs whose sizes
    /// differ by at most one. A part holds no edge rows; an empty part is
    /// dropped, so fewer than `k` parts come back when there are fewer
    /// than `k` nodes. Cached in `nodes-<k>` beside the merged files.
    ///
    /// # Errors
    ///
    /// A message naming the file that cannot be read or written.
    ///
    /// # Panics
    ///
    /// If `k` is 0.
    pub(crate) fn node_partitions(&self, k: usize) -> Result<Vec<CsvSet>, String> {
        assert!(k > 0, "at least one partition");
        let dir = self.merged.dir.join(format!("nodes-{k}"));
        build_dir(&dir, |tmp| self.write_node_partitions(k, tmp))?;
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

    /// Writes the node partitions of [`Prepared::node_partitions`] into
    /// `tmp` in one pass over the merged node rows, one file open at a
    /// time: part `i * k / total` of row `i` only grows with `i`.
    fn write_node_partitions(&self, k: usize, tmp: &Path) -> Result<(), String> {
        let is_nodes = |t: &Table| matches!(t.kind, TableKind::Nodes { .. });
        let total: u64 = self
            .tables
            .iter()
            .zip(&self.merged.rows)
            .filter(|(t, _)| is_nodes(t))
            .map(|(_, r)| r)
            .sum();
        // Row `i` of the node rows in table and row order goes to part
        // `i * k / total`: contiguous runs of `total / k` or one more.
        let part_of = |i: u64| -> usize {
            usize::try_from(u128::from(i) * k as u128 / u128::from(total)).expect("below k")
        };
        // The row counts of each part that has rows, by table.
        let mut counts: BTreeMap<usize, Vec<u64>> = BTreeMap::new();
        // The file being written: its part, table, path and writer.
        type Open = (
            usize,
            usize,
            PathBuf,
            csv::Writer<std::io::BufWriter<std::fs::File>>,
        );
        let mut open: Option<Open> = None;
        let mut at = 0u64;
        for (t, table) in self.tables.iter().enumerate() {
            if !is_nodes(table) || self.merged.rows[t] == 0 {
                continue;
            }
            let merged = self.merged.dir.join(format!("{}.csv", table.name));
            each_record(&merged, true, |rec| {
                let p = part_of(at);
                if open.as_ref().is_none_or(|o| (o.0, o.1) != (p, t)) {
                    if let Some((_, _, path, w)) = open.take() {
                        finish_csv(w, &path)?;
                    }
                    let pdir = tmp.join(format!("p{p}"));
                    if let std::collections::btree_map::Entry::Vacant(e) = counts.entry(p) {
                        std::fs::create_dir(&pdir).map_err(|e| io("create", &pdir, e))?;
                        e.insert(vec![0; self.tables.len()]);
                    }
                    let path = pdir.join(format!("{}.csv", table.name));
                    let mut w = csv_writer(&path)?;
                    w.write_record(&table.header)
                        .map_err(|e| io("write", &path, e))?;
                    open = Some((p, t, path, w));
                }
                let (_, _, path, w) = open.as_mut().expect("opened above");
                w.write_record(rec).map_err(|e| io("write", path, e))?;
                counts.get_mut(&p).expect("created above")[t] += 1;
                at += 1;
                Ok(())
            })?;
        }
        if let Some((_, _, path, w)) = open {
            finish_csv(w, &path)?;
        }
        for (p, c) in &counts {
            write_rows(&tmp.join(format!("p{p}")), c)?;
        }
        Ok(())
    }
}

/// The directory of the benchmark manifests in the dataset cache
/// (TS-30 Benchmark framework, Feeds; rmp #118).
pub(crate) const BENCH_MANIFESTS: &str = "prepared/bench";

/// Writes the manifest that `tools/lpg-bench`'s `GraphSource` reads for the
/// prepared dataset `p`, as `<cache>/prepared/bench/<dataset>-<part>.json`:
/// the merged directory relative to `cache`, the ID type, each table's
/// file, kind, labels or type, header, rows and dropped rows, the node and
/// edge totals, and an optional parameter file relative to `cache`
/// (rmp #118 DECISION). `part` is the tier, or the graph name for
/// Graphalytics. It holds metadata only, no dataset content, and lives in
/// the cache, never in the repository. The file is written under a
/// temporary name and renamed, so a reader never sees a partial one; an
/// existing manifest is replaced, so that it follows the latest merge.
///
/// # Errors
///
/// A message naming the file that cannot be written.
pub(crate) fn publish_bench_manifest(
    cache: &Path,
    dataset: &str,
    part: &str,
    p: &Prepared,
    params: Option<&Path>,
) -> Result<PathBuf, String> {
    let relative = |path: &Path| {
        path.strip_prefix(cache)
            .map(|r| r.display().to_string())
            .map_err(|_| {
                format!(
                    "{} is not under the cache {}",
                    path.display(),
                    cache.display()
                )
            })
    };
    let mut nodes = 0u64;
    let mut edges = 0u64;
    let tables: Vec<serde_json::Value> = p
        .tables
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let rows = p.merged.rows.get(i).copied().unwrap_or(0);
            let (kind, labels, ty) = match &t.kind {
                TableKind::Nodes { labels } => {
                    nodes += rows;
                    ("nodes", labels.clone(), None)
                }
                TableKind::Edges { ty } => {
                    edges += rows;
                    ("edges", Vec::new(), Some(ty.clone()))
                }
            };
            serde_json::json!({
                "name": t.name,
                "file": format!("{}.csv", t.name),
                "kind": kind,
                "labels": labels,
                "type": ty,
                "header": t.header,
                "rows": rows,
                "dropped": p.dropped.get(i).copied().unwrap_or(0),
            })
        })
        .collect();
    let doc = serde_json::json!({
        "format": 1,
        "dataset": dataset,
        "part": part,
        "dir": relative(&p.merged.dir)?,
        "id_type": match p.id_type {
            IdType::String => "string",
            IdType::Integer => "integer",
        },
        "nodes": nodes,
        "edges": edges,
        "tables": tables,
        "params": params.map(relative).transpose()?,
    });
    let dir = cache.join(BENCH_MANIFESTS);
    std::fs::create_dir_all(&dir).map_err(|e| io("create", &dir, e))?;
    let path = dir.join(format!("{}-{}.json", safe(dataset), safe(part)));
    let tmp = temp_sibling(&path);
    let text = serde_json::to_string_pretty(&doc).map_err(|e| io("encode", &path, e))?;
    std::fs::write(&tmp, text).map_err(|e| io("write", &tmp, e))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io("rename into", &path, e)
    })?;
    Ok(path)
}
