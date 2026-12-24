//! Files of import and export through the storage trait (TS-03,
//! `interfaces.md:93`; TS-26 Export files).
//!
//! - [`Reader`] and [`Writer`]: `io::Read` and `io::Write` over a
//!   [`StorageFile`], each with a fixed buffer outside the memory cap, as
//!   the 1 MiB copy buffer is (TS-26 Memory, TS-08).
//! - [`RecordMemory`]: the memory of the record being read, charged to the
//!   cap beyond a fixed allowance.
//! - [`Outputs`]: the files of one export or one report. Each is written
//!   as `<name>.<16 random hex>.tmp`, created exclusively;
//!   [`Outputs::commit`] syncs each, renames it to `<name>` with
//!   `rename_noreplace` and syncs the location, as the backup's `MANIFEST`
//!   is written (TS-26; `pg_basebackup`'s durable rename, R-PG
//!   `src/bin/pg_basebackup/pg_basebackup.c:2298-2321`, studied only).
//!   Creation fails if a target exists; a failure, or dropping the outputs
//!   before the commit, removes every file they wrote (UC-OPS-004 A1).

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use super::invalid_argument;
use crate::error::Error;
use crate::storage::error::{Error as StorageError, Result as StorageResult};
use crate::storage::memory::Reservation;
use crate::storage::pool::Pool;
use crate::storage::{Storage, StorageFile};

/// Bytes of the buffer of a [`Reader`] or a [`Writer`].
pub(crate) const BUFFER: usize = 64 << 10;

/// The suffix of an output file before its commit.
const TMP: &str = ".tmp";

/// Fails with 22N11 unless every name of `names` is a plain file name: not
/// empty, without `/` or NUL, not `.` or `..`, not ending with `.tmp`.
///
/// # Errors
///
/// 22N11.
pub(crate) fn check_names(names: &[&str]) -> Result<(), Error> {
    for (i, n) in names.iter().enumerate() {
        if n.is_empty() || n.contains(['/', '\0']) || *n == "." || *n == ".." || n.ends_with(TMP) {
            return Err(invalid_argument("a file name that is not a plain name"));
        }
        if names[..i].contains(n) {
            return Err(invalid_argument("a file name given twice"));
        }
    }
    Ok(())
}

/// `io::Read` over a storage file, from offset 0.
pub(crate) struct Reader {
    file: Box<dyn StorageFile>,
    at: u64,
}

impl Reader {
    /// Opens `location/name` through `storage`, buffered.
    ///
    /// # Errors
    ///
    /// 50N00 for an I/O failure, 22N11 for a missing file.
    pub(crate) fn open(
        storage: &dyn Storage,
        location: &Path,
        name: &str,
    ) -> Result<io::BufReader<Reader>, Error> {
        match storage.open(&location.join(name)) {
            Ok(file) => Ok(io::BufReader::with_capacity(BUFFER, Reader { file, at: 0 })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Err(invalid_argument("an input file does not exist"))
            }
            Err(e) => Err(io_error(e)),
        }
    }
}

impl io::Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read_at(buf, self.at)?;
        self.at += n as u64;
        Ok(n)
    }
}

/// Memory a record may take outside the memory cap: 1 MiB, as the copy
/// buffer of a backup (TS-26 Memory). An ordinary record stays below it,
/// so reading it asks the accountant for nothing.
pub(crate) const RECORD_FREE: u64 = 1 << 20;

/// Copies of a record's text that exist at once, at most: the reader's
/// buffer, which doubles as it grows, the parsed text, the strings of its
/// fields, their values, and the encoded record (TS-26 Memory).
pub(crate) const TEXT_COPIES: u64 = 6;

/// Memory charged per item of a list value besides its text: the slots of
/// the vectors it is read into, doubled as they grow, and its own
/// allocations. A fixed estimate above what `tests::robust` measures.
pub(crate) const ITEM: u64 = 240;

/// The longest text whose memory stays below [`RECORD_FREE`] whatever it
/// holds: no format takes more than [`ITEM`] for two bytes of text beside
/// its copies. A longer one is scanned for its items.
pub(crate) const SMALL_TEXT: usize = 8 << 10;

/// The memory of the record being read, charged to the memory cap beyond
/// [`RECORD_FREE`] (FR-LIM-003; rmp #387). The readers ask for it as the
/// record's text grows and before they parse it, so a record that does
/// not fit fails with 51N72 before its memory exists. Other readers bound
/// a record by a size option instead: DuckDB's `max_line_size`, 2 000 000
/// bytes by default (`src/include/duckdb/execution/operator/csv_scanner/csv_reader_options.hpp`,
/// `max_line_size_default`), Neo4j's CSV reader its buffer, 4 MiB
/// (`bufferSize`, `community/csv/src/main/java/org/neo4j/csv/reader/Configuration.java`,
/// 5.26; studied only). Here the
/// cap is the bound, and no option is needed (NFR-SIMP-001).
pub(crate) struct RecordMemory<'p> {
    /// `None` for the fuzz targets, which have no database.
    pool: Option<&'p Pool>,
    /// Bytes that stay until [`RecordMemory::release`], such as a GraphML
    /// key table.
    kept: u64,
    held: Option<Reservation>,
}

impl<'p> RecordMemory<'p> {
    pub(crate) fn new(pool: Option<&'p Pool>) -> RecordMemory<'p> {
        RecordMemory {
            pool,
            kept: 0,
            held: None,
        }
    }

    /// Makes the memory of the current record at least `bytes`, besides
    /// the bytes kept.
    ///
    /// # Errors
    ///
    /// [`StorageError::MemoryLimit`] when the cap cannot hold them.
    pub(crate) fn need(&mut self, bytes: u64) -> StorageResult<()> {
        let want = self.kept.saturating_add(bytes).saturating_sub(RECORD_FREE);
        let have = self.held.as_ref().map_or(0, Reservation::bytes);
        if want <= have {
            return Ok(());
        }
        let Some(pool) = self.pool else {
            return Ok(());
        };
        let more = pool.reserve(want - have)?;
        match &mut self.held {
            Some(h) => h.absorb(more),
            None => self.held = Some(more),
        }
        Ok(())
    }

    /// Keeps `bytes` more past the current record. The caller has asked
    /// for them with [`RecordMemory::need`] as part of the record.
    pub(crate) fn keep(&mut self, bytes: u64) {
        self.kept = self.kept.saturating_add(bytes);
    }

    /// Gives back `bytes` kept.
    pub(crate) fn release(&mut self, bytes: u64) {
        self.kept = self.kept.saturating_sub(bytes);
    }

    /// Ends the current record: only the bytes kept stay charged.
    pub(crate) fn end(&mut self) {
        let want = self.kept.saturating_sub(RECORD_FREE);
        if let Some(h) = &mut self.held {
            h.shrink(h.bytes().saturating_sub(want));
            if h.bytes() == 0 {
                self.held = None;
            }
        }
    }
}

/// `io::BufRead` over `r` that charges the text read since the record
/// began, times [`TEXT_COPIES`], before it reads more. A refusal is
/// carried by the `io::Error`, from which [`io_error`] takes it back.
pub(crate) struct Metered<'p, R> {
    r: R,
    pub(crate) mem: RecordMemory<'p>,
    /// Bytes read since [`Metered::end`].
    pub(crate) record: u64,
    /// Bytes read in all.
    pub(crate) total: u64,
}

impl<'p, R: io::BufRead> Metered<'p, R> {
    pub(crate) fn new(r: R, pool: Option<&'p Pool>) -> Metered<'p, R> {
        Metered {
            r,
            mem: RecordMemory::new(pool),
            record: 0,
            total: 0,
        }
    }

    /// Ends the current record.
    pub(crate) fn end(&mut self) {
        self.record = 0;
        self.mem.end();
    }
}

impl<R: io::BufRead> io::Read for Metered<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut from = io::BufRead::fill_buf(self)?;
        let n = io::Read::read(&mut from, buf)?;
        io::BufRead::consume(self, n);
        Ok(n)
    }
}

impl<R: io::BufRead> io::BufRead for Metered<'_, R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.mem
            .need(TEXT_COPIES.saturating_mul(self.record))
            .map_err(io::Error::other)?;
        self.r.fill_buf()
    }

    fn consume(&mut self, n: usize) {
        self.record += n as u64;
        self.total += n as u64;
        self.r.consume(n);
    }
}

/// `io::Write` over a storage file, from offset 0, through a fixed buffer.
pub(crate) struct Writer {
    file: Box<dyn StorageFile>,
    at: u64,
    buf: Vec<u8>,
}

impl Writer {
    fn new(file: Box<dyn StorageFile>) -> Writer {
        Writer {
            file,
            at: 0,
            buf: Vec::with_capacity(BUFFER),
        }
    }

    /// Writes the buffer and syncs the file.
    fn finish(&mut self) -> io::Result<()> {
        io::Write::flush(self)?;
        self.file.sync_data()
    }
}

impl io::Write for Writer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buf.len() + data.len() > BUFFER {
            self.flush()?;
        }
        if data.len() >= BUFFER {
            self.file.write_at(data, self.at)?;
            self.at += data.len() as u64;
        } else {
            self.buf.extend_from_slice(data);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            self.file.write_at(&self.buf, self.at)?;
            self.at += self.buf.len() as u64;
            self.buf.clear();
        }
        Ok(())
    }
}

/// 50N00 for an I/O failure (TS-26: storage full or any other I/O
/// failure); a memory refusal carried through `io::Error` ([`Metered`]) as
/// itself, 51N72.
pub(crate) fn io_error(e: io::Error) -> Error {
    match e.downcast::<StorageError>() {
        Ok(refused) => Error::from(refused),
        Err(e) => Error::from(StorageError::Io(e)),
    }
}

/// The output files of one export or report (module documentation).
pub(crate) struct Outputs<'s> {
    storage: &'s dyn Storage,
    location: PathBuf,
    /// Each file's name, temporary path and writer, in creation order.
    files: Vec<(String, PathBuf, Writer)>,
    /// Names already renamed by a commit in progress.
    renamed: Vec<String>,
    committed: bool,
}

impl<'s> Outputs<'s> {
    /// Checks that no file of `names` exists in `location`, before any is
    /// created: the export then writes nothing if one does.
    ///
    /// # Errors
    ///
    /// 22N11 if a target exists or the location cannot be listed.
    pub(crate) fn new(
        storage: &'s dyn Storage,
        location: &Path,
        names: &[&str],
    ) -> Result<Outputs<'s>, Error> {
        let present: Vec<OsString> = storage
            .list(location)
            .map_err(|_| invalid_argument("the output location cannot be listed"))?;
        if names.iter().any(|n| present.iter().any(|p| p == *n)) {
            return Err(invalid_argument("an output file exists"));
        }
        Ok(Outputs {
            storage,
            location: location.to_path_buf(),
            files: Vec::new(),
            renamed: Vec::new(),
            committed: false,
        })
    }

    /// Creates the temporary file of `name` and returns its index for
    /// [`Outputs::writer`]. Each export has temporary names of its own,
    /// `<name>.<16 random hexadecimal digits>.tmp`, created exclusively: a
    /// concurrent export of the same name writes another file, and a file
    /// left by a crash never blocks a later export (rmp #57 FINDINGs 457,
    /// 473). The `tempfile` crate builds its names the same way, a random
    /// suffix created with `O_EXCL` and retried on a collision (3.27.0
    /// `src/util.rs` `create_helper`, `NUM_RETRIES`), and commits with a
    /// no-replace persist (`persist_noclobber`: `renameat2` with
    /// `RENAME_NOREPLACE`, else `link` and `unlink`, `src/file/imp/unix.rs:111-127`),
    /// as [`Outputs::commit`] does.
    ///
    /// # Errors
    ///
    /// 50N00.
    pub(crate) fn create(&mut self, name: &str) -> Result<usize, Error> {
        let mut tries = 0;
        let (path, file) = loop {
            let path = self
                .location
                .join(format!("{name}.{:016x}{TMP}", rand::random::<u64>()));
            match self.storage.create(&path) {
                Ok(f) => break (path, f),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 8 => tries += 1,
                Err(e) => return Err(io_error(e)),
            }
        };
        self.files.push((name.to_owned(), path, Writer::new(file)));
        Ok(self.files.len() - 1)
    }

    /// The writer of file `i`.
    pub(crate) fn writer(&mut self, i: usize) -> &mut Writer {
        &mut self.files[i].2
    }

    /// Syncs every file, renames each to its name without replacing an
    /// existing file ([`Storage::rename_noreplace`]) and syncs the
    /// location (module documentation). On failure every file this export
    /// wrote is removed.
    ///
    /// # Errors
    ///
    /// 22N11 if a target was created during the export; 50N00.
    pub(crate) fn commit(self) -> Result<(), Error> {
        self.commit_after(|| Ok(()))
    }

    /// [`Outputs::commit`], calling `point` between the syncs, which may
    /// take long, and the first rename: the last point a stop can end the
    /// export at.
    ///
    /// # Errors
    ///
    /// As [`Outputs::commit`]; those of `point`.
    pub(crate) fn commit_after(
        mut self,
        point: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        for (_, _, w) in &mut self.files {
            w.finish().map_err(io_error)?;
        }
        point()?;
        for (name, tmp, _) in &self.files {
            match self
                .storage
                .rename_noreplace(tmp, &self.location.join(name))
            {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(invalid_argument("an output file exists"));
                }
                Err(e) => return Err(io_error(e)),
            }
            self.renamed.push(name.clone());
        }
        self.storage.sync_dir(&self.location).map_err(io_error)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for Outputs<'_> {
    /// Removes every file of an export that did not commit: the renamed
    /// targets and the temporary files (UC-OPS-004 A1). A removal that
    /// fails leaves a target the next export of that name refuses, or a
    /// temporary file that blocks nothing.
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        for (name, tmp, _) in &self.files {
            let path = if self.renamed.contains(name) {
                self.location.join(name)
            } else {
                tmp.clone()
            };
            let _ = self.storage.remove(&path);
        }
        if !self.files.is_empty() {
            let _ = self.storage.sync_dir(&self.location);
        }
    }
}
