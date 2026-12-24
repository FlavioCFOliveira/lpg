//! Online physical backup (TS-26 backup steps 1-5; task #18).
//!
//! 1. A checkpoint runs and its redo point becomes `start`; WAL recycling
//!    is held at `start` before the checkpoint recycles anything
//!    ([`checkpoint::run_held`]), so every segment that holds an LSN at or
//!    above `start` stays until the hold is released.
//! 2. `CONTROL`, read under its latch, and every byte of `data-<g>` are
//!    copied to the target through the storage trait. Commits go on: a page
//!    written during the copy may be copied old, new or torn, but it was
//!    changed after `start` through a logged commit, so its full image is in
//!    the WAL copied next (TS-26). The checksum of every page copied is
//!    verified (Page verification, below).
//! 3. `stop` is the durable LSN, and the data file's length at `stop` is
//!    recorded. The WAL from `start` to `stop` is copied: one artefact file
//!    per segment that holds an LSN in `[start, stop]`, named as the
//!    segment and holding that segment's bytes of the range. Every commit
//!    durable at `stop` is therefore in the backup, and no later one.
//! 4. The hold is released.
//! 5. Every artefact file is synced, then the target; `MANIFEST` is written
//!    last, as `MANIFEST.tmp`, synced, renamed and the target synced again
//!    (the completion marker).
//!
//! A failed read of the database (its `CONTROL`, data file or WAL) is a
//! failed read like any other: it sets the unusable latch (TS-12). A failed
//! write to the target fails only the backup.
//!
//! **Bulk builds.** The pages a bulk build writes bypass the WAL
//! ([`crate::storage::btree::bulk`]), so the backup's WAL copy cannot
//! cover them.
//!
//! - A backup and the bulk build of a fast initial load exclude each other
//!   for their whole run ([`crate::tx::bulk_latch`]):
//!   a backup requested while a fast load runs fails with
//!   [`Error::LoadRunning`] before it writes anything (FR-OPS-001); a fast
//!   load requested while a backup runs waits until the backup ends
//!   (TS-26).
//! - An index build or a constraint's owned-index build runs during a
//!   backup. Only the commits that make its unlogged pages part of the
//!   database, its install and each step of its release, exclude a backup
//!   ([`crate::tx::bulk_latch`]): the backup
//!   waits for the steps in progress, and a step waits for the backup. So
//!   no such commit lies in the copied WAL range. A build whose install
//!   precedes the backup has its pages written and synced before it, so the
//!   data copy holds them, and later changes are logged. A build not yet
//!   installed at `stop` is, in the restored database, a POPULATING index
//!   whose pages are owned by its build record, or a constraint not yet
//!   created: the open releases the record and builds the index again, as
//!   after a crash at that point. MySQL Enterprise Backup likewise treats
//!   an index built without redo as unsafe to copy until a backup lock
//!   that DDL waits for is held (R-MYSQL @ `49ef33f7`
//!   `storage/innobase/log/log0recv.cc:1641-1650`, `MLOG_INDEX_LOAD`;
//!   `sql/lock.cc:754-763`, DDL takes `BACKUP_LOCK` in intention-exclusive
//!   mode; GPL, studied only).
//!
//! - A request whose build is stopped during a backup leaves the build's
//!   pages to the backup, which releases them once its range has ended.
//!
//! **Stops.** A backup checks its status before each chunk it copies and
//! before it writes the `MANIFEST`, so that `close` ends one that is still
//! running at its timeout: the artefact then has no `MANIFEST` and is
//! incomplete.
//!
//! This is PostgreSQL's base backup: a checkpoint, a copy of the files
//! while the server runs, and the WAL from the backup's start to its stop
//! (R-PG `src/backend/access/transam/xlog.c`, `do_pg_backup_start` and
//! `do_pg_backup_stop`), with a manifest of the WAL range and a CRC-32C per
//! file (`src/backend/backup/basebackup.c:657-660, 729`), written durably
//! after the data (`src/bin/pg_basebackup/pg_basebackup.c:2298-2321`).
//! RocksDB's `Checkpoint` likewise copies the WAL into a flat target
//! directory (R-ROCKS `utilities/checkpoint/checkpoint_impl.cc:472-484`).
//!
//! **Page verification** (rmp #392). A page damaged on disk must not enter
//! a backup whose own checksums then vouch for it. Every page below the page
//! count at `start` is verified as it is copied. Pages above it are in use
//! only since `start`: a commit logged their full image, or a running bulk
//! build owns them, which a restore releases. The pages of such a build
//! below the count, listed in its build record, may be unwritten and are
//! not verified either. A page that fails is either damaged or was read in
//! the middle of its write, so it is read again, up to [`READS`] times.
//! A page in use is written after `start` only if it was changed after
//! `start`, and only once its log records are durable
//! ([`crate::storage::pool`], WAL before data), and the first of them is
//! its full image (TS-10): so if a page still fails and the WAL durable
//! after the read holds an image of it, a restore replaces what was copied
//! and the page is accepted; otherwise it is damaged and the backup fails
//! with [`Error::Corruption`] and no `MANIFEST`. The one page written
//! without an image is a free page that an undone batch had taken (TS-16
//! step 6), which only the repeated read covers. PostgreSQL's base backup
//! verifies pages the same way: it reads a failing page again before it
//! reports it, and skips a page whose LSN is at or above the backup's
//! start, since WAL replay restores it (R-PG @ `4aa1e5c`
//! `src/backend/backup/basebackup.c:2005-2115, 2186-2231`). The log decides
//! here, not the LSN of a page whose checksum has failed.
//!
//! **`MANIFEST`** layout, integers little-endian:
//!
//! | Size | Field |
//! |---|---|
//! | 8 | magic `LPGMANI\0` |
//! | 4 | layout version of this file, 1 |
//! | 4 | database format version |
//! | 16 | database UUID |
//! | 8 | generation `<g>` |
//! | 4 | page size |
//! | 8 | `start` |
//! | 8 | `stop` |
//! | 8 | length of `data-<g>` at `stop` |
//! | 4 | number of files |
//! | per file | name length (2), name, length (8), CRC-32C (4) |
//! | 4 | CRC-32C of every byte before it |

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use super::{COPY_BUFFER, copy_range, read_whole};
use crate::storage::engine::{CONTROL, Engine, data_name};
use crate::storage::error::{Error, Result};
use crate::storage::page::{self, PAGE_BYTES, PAGE_SIZE};
use crate::storage::wal::{SEGMENT_SPAN, segment_name};
use crate::storage::{Storage, StorageFile, checkpoint, recovery};
use crate::tx::bulk_latch::LoadGuard;

/// Name of the completion marker.
pub(crate) const MANIFEST: &str = "MANIFEST";
/// Name `MANIFEST` is written under before its rename.
pub(crate) const MANIFEST_TMP: &str = "MANIFEST.tmp";

const MAGIC: [u8; 8] = *b"LPGMANI\0";
const LAYOUT: u32 = 1;

/// One artefact file listed in `MANIFEST`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileEntry {
    /// File name in the artefact.
    pub(crate) name: String,
    /// Length in bytes.
    pub(crate) len: u64,
    /// CRC-32C of its bytes.
    pub(crate) crc: u32,
}

/// The content of `MANIFEST`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Manifest {
    /// Database format version.
    pub(crate) format_version: u32,
    /// Database UUID.
    pub(crate) uuid: [u8; 16],
    /// Generation `<g>`.
    pub(crate) generation: u64,
    /// Page size.
    pub(crate) page_size: u32,
    /// Redo point of the backup's checkpoint.
    pub(crate) start: u64,
    /// Durable LSN when the WAL copy began.
    pub(crate) stop: u64,
    /// Length of `data-<g>` at `stop`.
    pub(crate) data_len: u64,
    /// Every other file, `CONTROL` and `data-<g>` first, then the segments
    /// in LSN order.
    pub(crate) files: Vec<FileEntry>,
}

impl Manifest {
    /// The bytes of `MANIFEST`.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&MAGIC);
        b.extend_from_slice(&LAYOUT.to_le_bytes());
        b.extend_from_slice(&self.format_version.to_le_bytes());
        b.extend_from_slice(&self.uuid);
        b.extend_from_slice(&self.generation.to_le_bytes());
        b.extend_from_slice(&self.page_size.to_le_bytes());
        b.extend_from_slice(&self.start.to_le_bytes());
        b.extend_from_slice(&self.stop.to_le_bytes());
        b.extend_from_slice(&self.data_len.to_le_bytes());
        b.extend_from_slice(&(self.files.len() as u32).to_le_bytes());
        for f in &self.files {
            b.extend_from_slice(&(f.name.len() as u16).to_le_bytes());
            b.extend_from_slice(f.name.as_bytes());
            b.extend_from_slice(&f.len.to_le_bytes());
            b.extend_from_slice(&f.crc.to_le_bytes());
        }
        let crc = crc32c::crc32c(&b);
        b.extend_from_slice(&crc.to_le_bytes());
        b
    }

    /// Decodes `MANIFEST`, or `None` if its checksum, magic or layout is
    /// wrong.
    pub(crate) fn decode(b: &[u8]) -> Option<Manifest> {
        let body = b.get(..b.len().checked_sub(4)?)?;
        let crc = u32::from_le_bytes(b[body.len()..].try_into().ok()?);
        if crc != crc32c::crc32c(body) {
            return None;
        }
        let mut r = Reader { b: body, at: 0 };
        if r.take(8)? != MAGIC || r.u32()? != LAYOUT {
            return None;
        }
        let mut m = Manifest {
            format_version: r.u32()?,
            uuid: r.take(16)?.try_into().ok()?,
            generation: r.u64()?,
            page_size: r.u32()?,
            start: r.u64()?,
            stop: r.u64()?,
            data_len: r.u64()?,
            files: Vec::new(),
        };
        for _ in 0..r.u32()? {
            let n = usize::from(u16::from_le_bytes(r.take(2)?.try_into().ok()?));
            let name = String::from_utf8(r.take(n)?.to_vec()).ok()?;
            m.files.push(FileEntry {
                name,
                len: r.u64()?,
                crc: r.u32()?,
            });
        }
        (r.at == body.len()).then_some(m)
    }
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
}

/// Figures of one backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BackupStats {
    /// The manifest written.
    pub(crate) manifest: Manifest,
    /// Bytes of WAL copied: `stop - start`.
    pub(crate) wal_bytes: u64,
    /// Time from the start of step 1 to the release of the hold.
    pub(crate) held: Duration,
}

/// Releases the recycling hold when dropped (step 4), also on failure.
struct Hold<'a> {
    engine: &'a Engine,
    at: u64,
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        self.engine.wal().release(self.at);
    }
}

/// Reads of a page that fails its checksum, the first included.
const READS: u32 = 10;
/// The pause before each repeated read, for a write in progress to end.
const REREAD_PAUSE: Duration = Duration::from_millis(1);
/// The most pages that fail their checksum before the log is read for
/// them; bounds the memory of [`PageCheck`].
const MAX_FAILED: usize = 1024;

/// Verifies the pages a backup copies (module documentation, Page
/// verification).
struct PageCheck<'a> {
    engine: &'a Engine,
    /// The redo point of the backup's checkpoint.
    start: u64,
    /// The page count at `start`.
    pages: u64,
    /// `(first page, pages)` of the bulk builds in progress.
    unwritten: Vec<(u64, u64)>,
    /// Pages that failed their checksum, not yet looked for in the log.
    failed: BTreeSet<u64>,
}

impl PageCheck<'_> {
    /// Verifies the pages in `buf`, read from `src` from page `first` on;
    /// a page that fails is read again into its place.
    ///
    /// # Errors
    ///
    /// As [`PageCheck::settle`]; [`Error::Io`] for a failed read, which sets
    /// the unusable latch.
    fn verify(&mut self, src: &dyn StorageFile, first: u64, buf: &mut [u8]) -> Result<()> {
        let health = &self.engine.core().health;
        for (i, page) in buf.as_chunks_mut::<PAGE_SIZE>().0.iter_mut().enumerate() {
            let p = first + i as u64;
            if p >= self.pages
                || page::verify(page, p)
                || self.unwritten.iter().any(|&(f, l)| (f..f + l).contains(&p))
            {
                continue;
            }
            let mut whole = false;
            for _ in 1..READS {
                std::thread::sleep(REREAD_PAUSE);
                read_whole(src, page, p * PAGE_BYTES).map_err(|e| health.fail(e))?;
                whole = page::verify(page, p);
                if whole {
                    break;
                }
            }
            if !whole {
                self.failed.insert(p);
                if self.failed.len() == MAX_FAILED {
                    self.settle()?;
                }
            }
        }
        Ok(())
    }

    /// Accepts the failed pages whose full image the log holds.
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] naming a page it does not hold, and errors of
    /// the log's reads; both set the unusable latch. [`Error::MemoryLimit`]
    /// if the read buffers do not fit the cap.
    fn settle(&mut self) -> Result<()> {
        if self.failed.is_empty() {
            return Ok(());
        }
        let core = self.engine.core();
        let end = core.wal.durable_lsn();
        recovery::drop_imaged(core, self.start, end, &mut self.failed).map_err(|e| match e {
            Error::MemoryLimit { .. } => e,
            e => core.health.fail(e),
        })?;
        match self.failed.first() {
            None => Ok(()),
            Some(p) => Err(core.health.fail(Error::Corruption(format!(
                "page {p} of the data file fails its checksum"
            )))),
        }
    }
}

/// The latches of a backup ([`crate::tx::bulk_latch`]). Dropped, it lets the
/// steps of bulk builds start again and releases the builds left to it,
/// before it lets a fast load start.
struct Latches<'a> {
    engine: &'a Engine,
    _load: LoadGuard<'a>,
}

impl Drop for Latches<'_> {
    fn drop(&mut self) {
        for owner in self.engine.core().mvcc.locks.bulk.end_backup() {
            // A failure leaves the record, whose pages the next open
            // releases.
            let _ = self.engine.release_build(owner);
        }
    }
}

impl Engine {
    /// Backs the open database up into `target`, an existing, empty
    /// directory of the database's storage (TS-26; module documentation).
    /// Commits and index builds continue meanwhile; it first waits for the
    /// install and release steps of bulk builds in progress; a fast load
    /// requested meanwhile, and an install or release step, wait for the
    /// backup.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] if `target` holds any entry, and
    /// [`Error::LoadRunning`] if a fast initial load runs, both without
    /// waiting and before anything is written; [`Error::Stopped`] once the
    /// handle's request is stopped; [`Error::Corruption`] for a
    /// damaged page of the data file, which sets the unusable latch
    /// (FR-REC-005); [`Error::Unusable`]; errors of the checkpoint,
    /// which set the unusable latch; [`Error::Io`] for a failed read of the
    /// database, which sets the unusable latch (TS-12), or for a failed
    /// write to the target, which leaves the database usable. Either way the
    /// artefact has no `MANIFEST`.
    pub(crate) fn backup(&self, target: &Path) -> Result<BackupStats> {
        let core = self.core();
        core.health.check()?;
        let s: &dyn Storage = &*core.storage;
        if !s.list(target)?.is_empty() {
            return Err(Error::InvalidArgument("the backup target is not empty"));
        }
        // FR-OPS-001: fail, do not wait, while a fast load holds the latch.
        let bulk = &core.mvcc.locks.bulk;
        let Some(load) = bulk.try_load() else {
            return Err(Error::LoadRunning);
        };
        // No install or release step of a bulk build commits until the end.
        bulk.begin_backup();
        let _latches = Latches {
            engine: self,
            _load: load,
        };
        bulk.no_step(|| self.status().and_then(|s| s.reason()))?;
        let began = Instant::now();
        // A failed read of the database sets the unusable latch (TS-12).
        let read_failed = |e: Error| core.health.fail(e);
        // Step 1.
        let checkpoint::Stats {
            redo: start,
            page_count,
            ..
        } = checkpoint::run_held(core)?;
        let hold = Hold {
            engine: self,
            at: start,
        };
        #[cfg(test)]
        crate::storage::wal::TestPoints::run(&core.wal.points.backup_started);
        let mut buf = vec![0u8; COPY_BUFFER];
        let mut files = Vec::new();
        let mut out = Vec::new();
        // Step 2.
        let (control, raw) = {
            let c = core.control();
            (*c.current(), c.raw().map_err(read_failed)?)
        };
        let f = s.create(&target.join(CONTROL))?;
        f.write_at(&raw, 0)?;
        files.push(super::backup::FileEntry {
            name: CONTROL.to_owned(),
            len: raw.len() as u64,
            crc: crc32c::crc32c(&raw),
        });
        out.push(f);
        let g = control.generation;
        let data = data_name(g);
        let src = s
            .open(&core.location.join(&data))
            .map_err(|e| read_failed(e.into()))?;
        let len = src.len().map_err(|e| read_failed(e.into()))?;
        let f = s.create(&target.join(&data))?;
        let mut check = PageCheck {
            engine: self,
            start,
            pages: page_count,
            unwritten: self
                .store()
                .build_records()?
                .into_iter()
                .flat_map(|(_, r)| r)
                .collect(),
            failed: BTreeSet::new(),
        };
        let mut crc = 0;
        let mut at = 0;
        while at < len {
            self.check_stopped()?;
            let n = (len - at).min(COPY_BUFFER as u64);
            let chunk = &mut buf[..n as usize];
            read_whole(&*src, chunk, at).map_err(read_failed)?;
            check.verify(&*src, at / PAGE_BYTES, chunk)?;
            f.write_at(chunk, at)?;
            crc = crc32c::crc32c_append(crc, chunk);
            at += n;
        }
        check.settle()?;
        files.push(FileEntry {
            name: data.clone(),
            len,
            crc,
        });
        out.push(f);
        #[cfg(test)]
        crate::storage::wal::TestPoints::run(&core.wal.points.backup_copied);
        // Step 3.
        let stop = core.wal.durable_lsn();
        let data_len = core.data.reserved_pages() * PAGE_BYTES;
        for first in core.wal.segment_lsns() {
            if first > stop || first + SEGMENT_SPAN <= start {
                continue;
            }
            let (from, to) = (start.max(first), stop.min(first + SEGMENT_SPAN));
            let name = segment_name(g, first);
            let seg = s
                .open(&core.wal.segment_path(first))
                .map_err(|e| read_failed(e.into()))?;
            let f = s.create(&target.join(&name))?;
            let (mut crc, mut at) = (0, 0);
            while at < to - from {
                self.check_stopped()?;
                let n = (to - from - at).min(COPY_BUFFER as u64);
                crc = copy_range(
                    &*seg,
                    from - first + at,
                    &*f,
                    at,
                    n,
                    &mut buf,
                    crc,
                    &read_failed,
                )?;
                at += n;
            }
            files.push(FileEntry {
                name,
                len: to - from,
                crc,
            });
            out.push(f);
        }
        // Step 4.
        drop(hold);
        let held = began.elapsed();
        // Step 5.
        for f in &out {
            self.check_stopped()?;
            f.sync_data()?;
        }
        s.sync_dir(target)?;
        // The last point a stop can end the backup at.
        self.begin_commit()?;
        let manifest = Manifest {
            format_version: control.format_version,
            uuid: control.uuid,
            generation: g,
            page_size: control.page_size,
            start,
            stop,
            data_len: data_len.max(len),
            files,
        };
        let bytes = manifest.encode();
        let tmp = target.join(MANIFEST_TMP);
        let f = s.create(&tmp)?;
        f.write_at(&bytes, 0)?;
        f.sync_data()?;
        drop(f);
        s.rename(&tmp, &target.join(MANIFEST))?;
        s.sync_dir(target)?;
        Ok(BackupStats {
            manifest,
            wal_bytes: stop - start,
            held,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests;
