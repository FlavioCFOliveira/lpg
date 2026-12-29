//! The paged data file `data-<g>` and its header page (TS-05).
//!
//! Page 0 is the header page. After the page header ([`page::HEADER_LEN`]
//! bytes) its body holds, integers little-endian:
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 24 | 8 | magic `LPGDATA\0` |
//! | 32 | 4 | format version |
//! | 36 | 4 | zero |
//! | 40 | 8 | head trunk of the free list (0: none) |
//! | 48 | 8 | next tree identifier |
//! | 56 | 8 | page count: pages `0..page_count` are in use or free-listed |
//! | 64 | 8 | tail trunk of the free list (0: none) |
//! | 72 | 8 | free page count: listed pages not yet taken, trunks excluded |
//! | 80 | 16 | database UUID, as in `CONTROL`; only a restore changes it |
//!
//! The UUID names the database the file belongs to, so that open refuses
//! the data file of another one ([`Datafile::check_database`]; rmp #489), as
//! PostgreSQL's WAL segments repeat the system identifier of `pg_control`
//! (R-PG @ `9d8a5ab` `src/include/access/xlog_internal.h:65`) and Lucene's
//! index files the identifier of their segment (R-LUCENE @ `3d903e3`
//! `codecs/CodecUtil.java:364`). A restore gives the copy a UUID of its own
//! before the file belongs to a database (rmp #528). No record of the WAL
//! changes the UUID: the image of page 0 in a restored log holds the UUID of
//! the source, and redo replaces it ([`set_database`]).
//!
//! Without the page count, the pages that are reserved but unused could
//! not be told from used ones after a reopen. SQLite keeps the same field
//! ("size of the database in pages", R-SQLITE `src/btreeInt.h`, file header
//! offset 28), and also the first free-list trunk and the number of free
//! pages (offsets 32 and 36; as ported by R-TURSO @ `1ce6968`
//! `core/storage/sqlite3_ondisk.rs:334-336`). The free-list fields are the
//! whole in-memory state of the free list
//! ([`super::freelist::Cursors`]).
//!
//! **Growth.** The file grows only by [`Datafile::ensure`], in extents of
//! 64 MiB or 1 % of the file, whichever is larger, each reserved with
//! [`StorageFile::reserve`] before any page in it is used. Pages are then
//! handed out by [`Datafile::allocate`]. Writes go only to reserved pages, so
//! a full device fails `ensure`, never a write or a read (FR-REC-007).

use crate::sync::atomic::{AtomicU64, Ordering};
use crate::sync::{Arc, Mutex, PoisonError};
use std::path::Path;

use super::error::{Error, Health, Result};
use super::page::{self, PAGE_BYTES, PAGE_SIZE, PageType};
use super::{Storage, StorageFile, btree};
use crate::obs::MetricsSink;
use crate::obs::names::store_size::{DATABASE, RESERVED_UNUSED};

const MAGIC: [u8; 8] = *b"LPGDATA\0";

/// Where page 0 holds the database UUID.
const UUID: std::ops::Range<usize> = 80..96;

/// The database UUID that the header page image `buf` holds, or `None` if
/// it does not start with the magic. The checksum is the caller's.
pub(crate) fn database(buf: &[u8]) -> Option<[u8; 16]> {
    (buf[24..32] == MAGIC).then(|| buf[UUID].try_into().expect("16 bytes"))
}

/// Writes the database UUID `uuid` into the header page image `buf`. The
/// checksum is the caller's.
pub(crate) fn set_database(buf: &mut [u8], uuid: &[u8; 16]) {
    buf[UUID].copy_from_slice(uuid);
}

/// Minimum extent: 64 MiB of pages (TS-05).
pub(crate) const MIN_EXTENT_PAGES: u64 = (64 << 20) / PAGE_BYTES;

/// Pages a data file can hold: every byte of the last one lies at an
/// offset positional I/O can address. `pread` and `pwrite` take an `off_t`,
/// a signed 64-bit offset on Linux, so the file ends at `i64::MAX` at most.
pub(crate) const MAX_PAGES: u64 = i64::MAX as u64 / PAGE_BYTES;

/// Pages of the next extent for a file of `pages` pages: 64 MiB, or 1 % of
/// the file if that is larger.
#[must_use]
pub(crate) fn extent_pages(pages: u64) -> u64 {
    MIN_EXTENT_PAGES.max(pages.div_ceil(100))
}

/// A tree that [`Datafile::create`] writes: how its leaves store keys,
/// and its entries, sorted by key.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bootstrap<'a> {
    /// The key storage of its leaves.
    pub(crate) keys: btree::Keys,
    /// Its entries, unstamped, in key order.
    pub(crate) entries: &'a [(Vec<u8>, Vec<u8>)],
}

/// The fields of the header page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Header {
    /// On-disk format version; must equal `CONTROL`'s (TS-05).
    pub(crate) format_version: u32,
    /// Head trunk of the persisted free list; 0 if empty.
    pub(crate) free_list_head: u64,
    /// Tail trunk of the persisted free list; 0 if empty.
    pub(crate) free_list_tail: u64,
    /// Pages listed in the free list and not yet taken, trunks excluded.
    pub(crate) free_pages: u64,
    /// Next tree identifier (TS-05).
    pub(crate) next_tree_id: u64,
    /// Pages in use or on the free list.
    pub(crate) page_count: u64,
    /// Database UUID; must equal `CONTROL`'s (TS-05).
    pub(crate) uuid: [u8; 16],
}

impl Header {
    /// Writes the header page image into `buf`, sealed.
    pub(crate) fn encode(&self, buf: &mut [u8]) {
        page::init(buf, PageType::Header, 0);
        buf[24..32].copy_from_slice(&MAGIC);
        buf[32..36].copy_from_slice(&self.format_version.to_le_bytes());
        buf[40..48].copy_from_slice(&self.free_list_head.to_le_bytes());
        buf[48..56].copy_from_slice(&self.next_tree_id.to_le_bytes());
        buf[56..64].copy_from_slice(&self.page_count.to_le_bytes());
        buf[64..72].copy_from_slice(&self.free_list_tail.to_le_bytes());
        buf[72..80].copy_from_slice(&self.free_pages.to_le_bytes());
        buf[UUID].copy_from_slice(&self.uuid);
        page::seal(buf, 0);
    }

    /// Writes the free-list fields, next tree identifier and page count
    /// into the header page image `buf`, leaving its page header and the
    /// other fields alone. The image is sealed when written.
    pub(crate) fn write_fields(&self, buf: &mut [u8]) {
        buf[40..48].copy_from_slice(&self.free_list_head.to_le_bytes());
        buf[48..56].copy_from_slice(&self.next_tree_id.to_le_bytes());
        buf[56..64].copy_from_slice(&self.page_count.to_le_bytes());
        buf[64..72].copy_from_slice(&self.free_list_tail.to_le_bytes());
        buf[72..80].copy_from_slice(&self.free_pages.to_le_bytes());
    }

    /// Reads a verified header page image.
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] if the page is not a header page.
    pub(crate) fn decode(buf: &[u8]) -> Result<Header> {
        let u64_at = |at: usize| u64::from_le_bytes(buf[at..at + 8].try_into().expect("8 bytes"));
        if page::page_type(buf) != Some(PageType::Header) || buf[24..32] != MAGIC {
            return Err(Error::Corruption(
                "page 0 of the data file is not a header page".into(),
            ));
        }
        Ok(Header {
            format_version: u32::from_le_bytes(buf[32..36].try_into().expect("4 bytes")),
            free_list_head: u64_at(40),
            next_tree_id: u64_at(48),
            page_count: u64_at(56),
            free_list_tail: u64_at(64),
            free_pages: u64_at(72),
            uuid: buf[UUID].try_into().expect("16 bytes"),
        })
    }
}

/// An open data file.
pub(crate) struct Datafile {
    file: Box<dyn StorageFile>,
    /// Pages reserved: the file length in pages.
    reserved: AtomicU64,
    /// Pages in use: `0..used` (the header's page count).
    used: AtomicU64,
    /// Serialises growth.
    grow: Mutex<()>,
    health: Arc<Health>,
    sink: Arc<dyn MetricsSink>,
}

impl Datafile {
    /// Creates `path` for the database `uuid` with its first extent
    /// reserved, page 0, page 1 and the trees `trees` written, and syncs it.
    /// Page 1 is the root leaf of the tree directory (TS-05); without it, the first read of page 1
    /// would fail its checksum. Tree `i + 1` of `trees` is rooted at page
    /// `i + 2`, a single leaf holding its entries, sorted, unstamped
    /// (frozen, TS-06), written directly and not through the WAL: the
    /// catalog tree with the default schema and default graph (TS-05
    /// Create, TS-17 Creation).
    ///
    /// # Errors
    ///
    /// [`Error::Io`]; ENOSPC if the first extent does not fit;
    /// [`Error::InvalidArgument`] if a tree's entries do not fit one leaf.
    pub(crate) fn create(
        storage: &dyn Storage,
        path: &Path,
        format_version: u32,
        uuid: [u8; 16],
        health: Arc<Health>,
        sink: Arc<dyn MetricsSink>,
        trees: &[Bootstrap<'_>],
    ) -> Result<Datafile> {
        let data = Datafile {
            file: storage.create(path)?,
            reserved: AtomicU64::new(0),
            used: AtomicU64::new(0),
            grow: Mutex::new(()),
            health,
            sink,
        };
        let n = trees.len() as u64;
        data.ensure(2 + n)?;
        for p in 0..2 + n {
            let got = data.allocate()?;
            debug_assert_eq!(got, p);
        }
        let mut buf = vec![0u8; PAGE_SIZE];
        Header {
            format_version,
            free_list_head: 0,
            free_list_tail: 0,
            free_pages: 0,
            next_tree_id: 1 + n,
            page_count: 2 + n,
            uuid,
        }
        .encode(&mut buf);
        data.write_page(0, &buf)?;
        let directory: Vec<(Vec<u8>, Vec<u8>)> = (1..=n)
            .map(|id| (id.to_be_bytes().to_vec(), (id + 1).to_le_bytes().to_vec()))
            .collect();
        let leaf = |buf: &mut Vec<u8>, id: u64, keys, entries: &[(Vec<u8>, Vec<u8>)]| {
            let mut es = btree::node::Entries::default();
            es.set_keys(keys);
            for (k, v) in entries {
                es.push(k, btree::node::Value::Inline(v));
            }
            buf.fill(0);
            let at = btree::node::Place {
                tree: id,
                level: 0,
                high_key: None,
                right: btree::node::NONE,
            };
            let fits = entries.windows(2).all(|w| w[0].0 < w[1].0)
                && entries.iter().all(|(k, v)| {
                    k.len() <= btree::node::MAX_KEY && v.len() <= btree::node::MAX_INLINE
                })
                && btree::node::write_leaf(
                    buf,
                    at,
                    &es,
                    0..es.len(),
                    &mut btree::node::Encoder::default(),
                );
            if fits {
                Ok(())
            } else {
                Err(Error::InvalidArgument(
                    "the entries of a created tree do not fit one leaf",
                ))
            }
        };
        leaf(&mut buf, 0, btree::Keys::Prefix, &directory)?;
        page::seal(&mut buf, 1);
        data.write_page(1, &buf)?;
        for (i, t) in trees.iter().enumerate() {
            let (id, p) = (i as u64 + 1, i as u64 + 2);
            leaf(&mut buf, id, t.keys, t.entries)?;
            page::seal(&mut buf, p);
            data.write_page(p, &buf)?;
        }
        data.sync()?;
        Ok(data)
    }

    /// Opens an existing data file and reads its header page. The caller
    /// checks the header's format version against `CONTROL`.
    ///
    /// # Errors
    ///
    /// As [`Datafile::attach`] and [`Datafile::load_header`].
    pub(crate) fn open(
        file: Box<dyn StorageFile>,
        health: Arc<Health>,
        sink: Arc<dyn MetricsSink>,
    ) -> Result<(Datafile, Header)> {
        let data = Datafile::attach(file, health, sink)?;
        let header = data.load_header()?;
        Ok((data, header))
    }

    /// Opens an existing data file without reading any page: recovery
    /// writes pages into it before its header is read (TS-10, TS-13).
    /// Until [`Datafile::load_header`], no page counts as in use.
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] if the file holds no page; [`Error::Io`].
    pub(crate) fn attach(
        file: Box<dyn StorageFile>,
        health: Arc<Health>,
        sink: Arc<dyn MetricsSink>,
    ) -> Result<Datafile> {
        let reserved = file.len()? / PAGE_BYTES;
        if reserved == 0 {
            return Err(Error::Corruption("the data file holds no page".into()));
        }
        Ok(Datafile {
            file,
            reserved: AtomicU64::new(reserved),
            used: AtomicU64::new(0),
            grow: Mutex::new(()),
            health,
            sink,
        })
    }

    /// Checks that the file belongs to the database `uuid`: page 0 holds
    /// the magic and that UUID. Called before recovery, when page 0 may be
    /// torn, so its checksum is left to [`Datafile::load_header`]. Both
    /// fields lie in the first 512-byte sector and no write to the file of a
    /// database changes them, so a page torn between sectors still holds them.
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] for the file of another database, or for one
    /// whose first sector is damaged; [`Error::Io`].
    pub(crate) fn check_database(&self, uuid: &[u8; 16]) -> Result<()> {
        let mut buf = vec![0u8; PAGE_SIZE];
        self.read_page_unverified(0, &mut buf)?;
        match database(&buf) {
            Some(u) if u == *uuid => Ok(()),
            Some(_) => Err(Error::Corruption(
                "the data file belongs to another database than CONTROL".into(),
            )),
            None => Err(Error::Corruption(
                "page 0 of the data file is not a header page".into(),
            )),
        }
    }

    /// Reads the header page and takes its page count as the pages in use.
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] if page 0 fails its checksum or is not a header
    /// page, or if the page count exceeds the file; [`Error::Io`].
    pub(crate) fn load_header(&self) -> Result<Header> {
        let reserved = self.reserved_pages();
        let mut buf = vec![0u8; PAGE_SIZE];
        self.read_page(0, &mut buf)?;
        let header = Header::decode(&buf)?;
        if header.page_count == 0 || header.page_count > reserved {
            return Err(Error::Corruption(format!(
                "header page count {} outside the file's {reserved} pages",
                header.page_count
            )));
        }
        self.used.store(header.page_count, Ordering::Release);
        self.report();
        Ok(header)
    }

    /// Pages in use or on the free list: the header's page count, kept
    /// here as pages come into use and written to page 0 by each batch.
    #[must_use]
    pub(crate) fn page_count(&self) -> u64 {
        self.used.load(Ordering::Acquire)
    }

    /// Pages reserved, that is the file length in pages.
    #[must_use]
    pub(crate) fn reserved_pages(&self) -> u64 {
        self.reserved.load(Ordering::Acquire)
    }

    /// Pages reserved and not yet in use.
    #[must_use]
    pub(crate) fn unused_pages(&self) -> u64 {
        // `used` never exceeds `reserved`, and `reserved` never decreases.
        let used = self.used.load(Ordering::Acquire);
        self.reserved_pages() - used
    }

    /// Sets the page count back to `pages`, the value before a batch that
    /// is being undone: the pages it took from the reserve return to it
    /// (TS-16 step 6), and pages it returned to the reserve
    /// ([`Datafile::return_to_reserve`]) are in use again. Called under the
    /// commit latch, the only place the page count changes.
    pub(crate) fn rollback_page_count(&self, pages: u64) {
        debug_assert!(pages <= self.reserved_pages());
        self.used.store(pages, Ordering::Release);
        self.report();
    }

    /// Lowers the page count to `pages`: pages `pages..page_count` return
    /// to the reserve. Called under the commit latch, for pages that no
    /// tree and no free-list entry refers to (a bulk build's unused pages,
    /// [`super::btree::bulk`]).
    pub(crate) fn return_to_reserve(&self, pages: u64) {
        debug_assert!(pages <= self.page_count());
        self.used.store(pages, Ordering::Release);
        self.report();
    }

    /// Makes sure at least `pages` reserved pages beyond those in use exist
    /// at the time of the call, reserving whole extents as needed with one
    /// `reserve` call (TS-05), then syncing the file, so that its new length
    /// is durable before any page of the extent is used.
    ///
    /// Without the sync, a power loss could leave the file at its old
    /// length with a durable header page count beyond it: a bulk build
    /// commits the count of its pages, which have no full-page image in the
    /// WAL that would make redo extend the file (rmp #379).
    ///
    /// # Errors
    ///
    /// ENOSPC or EDQUOT ([`Error::is_no_space`]) if no space is left;
    /// nothing changes and the database stays usable (FR-REC-007).
    /// [`std::io::ErrorKind::FileTooLarge`] if the file would exceed
    /// [`MAX_PAGES`]; nothing changes. Any other I/O error sets the unusable
    /// latch.
    pub(crate) fn ensure(&self, pages: u64) -> Result<()> {
        self.health.check()?;
        let _grow = self.grow.lock().unwrap_or_else(PoisonError::into_inner);
        let reserved = self.reserved_pages();
        let needed = self
            .used
            .load(Ordering::Acquire)
            .checked_add(pages)
            .filter(|&n| n <= MAX_PAGES)
            .ok_or_else(|| Error::Io(std::io::ErrorKind::FileTooLarge.into()))?;
        let mut target = reserved;
        while target < needed {
            target = (target + extent_pages(target)).min(MAX_PAGES);
        }
        if target == reserved {
            return Ok(());
        }
        let len = (target - reserved) * PAGE_BYTES;
        if let Err(e) = super::reserve(&*self.file, reserved * PAGE_BYTES, len) {
            let e = Error::from(e);
            return Err(if e.is_no_space() {
                e
            } else {
                self.health.fail(e)
            });
        }
        self.file
            .sync_data()
            .map_err(|e| self.health.fail(e.into()))?;
        self.reserved.store(target, Ordering::Release);
        self.report();
        Ok(())
    }

    /// Takes the next reserved, unused page and returns its number.
    ///
    /// # Errors
    ///
    /// ENOSPC if no reserved page is left; call [`Datafile::ensure`] first.
    pub(crate) fn allocate(&self) -> Result<u64> {
        self.health.check()?;
        let reserved = self.reserved_pages();
        let mut used = self.used.load(Ordering::Acquire);
        let page = loop {
            if used >= reserved {
                return Err(Error::Io(std::io::ErrorKind::StorageFull.into()));
            }
            match self.used.compare_exchange_weak(
                used,
                used + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(page) => break page,
                Err(now) => used = now,
            }
        };
        self.report();
        Ok(page)
    }

    /// Takes the next `n` reserved, unused pages, which are consecutive,
    /// and returns the first: a run of a bulk build ([`super::btree::bulk`]).
    ///
    /// # Errors
    ///
    /// ENOSPC if fewer than `n` reserved pages are left; call
    /// [`Datafile::ensure`] first.
    pub(crate) fn allocate_run(&self, n: u64) -> Result<u64> {
        self.health.check()?;
        let reserved = self.reserved_pages();
        let mut used = self.used.load(Ordering::Acquire);
        let first = loop {
            if used.checked_add(n).is_none_or(|end| end > reserved) {
                return Err(Error::Io(std::io::ErrorKind::StorageFull.into()));
            }
            match self.used.compare_exchange_weak(
                used,
                used + n,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(first) => break first,
                Err(now) => used = now,
            }
        };
        self.report();
        Ok(first)
    }

    /// Reads page `page_no` into `buf` and verifies its checksum (TS-12).
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a page outside the file. A failed or
    /// short read is [`Error::Io`] or [`Error::Corruption`], and a checksum
    /// failure is [`Error::Corruption`]; all three set the unusable latch.
    pub(crate) fn read_page(&self, page_no: u64, buf: &mut [u8]) -> Result<()> {
        if page_no >= self.reserved_pages() {
            return Err(Error::InvalidArgument("page outside the data file"));
        }
        match self.file.read_at(buf, page_no * PAGE_BYTES) {
            Err(e) => Err(self.health.fail(e.into())),
            Ok(n) if n < PAGE_SIZE => Err(self.health.fail(Error::Corruption(format!(
                "data file ends inside page {page_no}"
            )))),
            Ok(_) if !page::verify(buf, page_no) => Err(self.health.fail(Error::Corruption(
                format!("page {page_no} fails its checksum"),
            ))),
            Ok(_) => Ok(()),
        }
    }

    /// Reads page `page_no` into `buf` and returns whether its checksum
    /// holds, without setting the unusable latch on a mismatch: for the
    /// integrity check, which reports every bad page.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a page outside the file; a failed or
    /// short read, which sets the unusable latch.
    pub(crate) fn read_page_unverified(&self, page_no: u64, buf: &mut [u8]) -> Result<bool> {
        if page_no >= self.reserved_pages() {
            return Err(Error::InvalidArgument("page outside the data file"));
        }
        match self.file.read_at(buf, page_no * PAGE_BYTES) {
            Err(e) => Err(self.health.fail(e.into())),
            Ok(n) if n < PAGE_SIZE => Err(self.health.fail(Error::Corruption(format!(
                "data file ends inside page {page_no}"
            )))),
            Ok(_) => Ok(page::verify(buf, page_no)),
        }
    }

    /// Writes the sealed page image `buf` at page `page_no`. Only reserved
    /// pages are written (TS-05).
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a page outside the reserved space;
    /// [`Error::Io`], which sets the unusable latch.
    pub(crate) fn write_page(&self, page_no: u64, buf: &[u8]) -> Result<()> {
        if page_no >= self.reserved_pages() {
            return Err(Error::InvalidArgument(
                "page outside the reserved data file",
            ));
        }
        self.file
            .write_at(buf, page_no * PAGE_BYTES)
            .map_err(|e| self.health.fail(e.into()))
    }

    /// `sync_data` on the file.
    ///
    /// # Errors
    ///
    /// [`Error::Io`], which sets the unusable latch.
    pub(crate) fn sync(&self) -> Result<()> {
        self.file
            .sync_data()
            .map_err(|e| self.health.fail(e.into()))
    }

    /// Reports the store-size gauges.
    fn report(&self) {
        self.sink
            .gauge(DATABASE, self.reserved_pages() * PAGE_BYTES);
        self.sink
            .gauge(RESERVED_UNUSED, self.unused_pages() * PAGE_BYTES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obs::recording::RecordingSink;
    use crate::storage::FsStorage;
    use crate::storage::fault::{Call, Crash, FaultStorage, Kind};

    fn create(storage: &dyn Storage, path: &Path) -> (Datafile, Arc<RecordingSink>) {
        let sink = Arc::new(RecordingSink::default());
        let data =
            Datafile::create(storage, path, 1, [7; 16], Arc::default(), sink.clone(), &[]).unwrap();
        (data, sink)
    }

    #[test]
    fn extent_rule() {
        assert_eq!(MIN_EXTENT_PAGES, 8192);
        assert_eq!(extent_pages(0), 8192);
        assert_eq!(extent_pages(819_200), 8192); // 6.25 GiB: 1 % = 64 MiB
        assert_eq!(extent_pages(819_201), 8193);
        assert_eq!(extent_pages(13_107_200), 131_072); // 100 GiB: 1 GiB
    }

    #[test]
    fn create_writes_header_and_reserves_first_extent() {
        let dir = crate::test_support::graph_dir();
        let path = dir.path().join("data-1");
        let (data, sink) = create(&crate::test_support::NoFlush, &path);
        assert_eq!(data.reserved_pages(), MIN_EXTENT_PAGES);
        assert_eq!(data.unused_pages(), MIN_EXTENT_PAGES - 2);
        let m = sink.snapshot();
        assert_eq!(m.gauge(DATABASE), Some(64 << 20));
        assert_eq!(m.gauge(RESERVED_UNUSED), Some((64 << 20) - 2 * PAGE_BYTES));
        drop(data);
        let (data, header) = Datafile::open(
            crate::test_support::NoFlush.open(&path).unwrap(),
            Arc::default(),
            sink,
        )
        .unwrap();
        assert_eq!(
            header,
            Header {
                format_version: 1,
                free_list_head: 0,
                free_list_tail: 0,
                free_pages: 0,
                next_tree_id: 1,
                page_count: 2,
                uuid: [7; 16],
            }
        );
        assert_eq!(data.unused_pages(), MIN_EXTENT_PAGES - 2);
        // Page 1, the directory root, passes its checksum (#13 finding).
        let mut buf = vec![0u8; PAGE_SIZE];
        data.read_page(1, &mut buf).unwrap();
        assert_eq!(page::page_type(&buf), Some(PageType::Leaf));
    }

    #[test]
    fn ensure_grows_by_whole_extents_in_one_reserve() {
        let dir = crate::test_support::graph_dir();
        let s = FaultStorage::new(Box::new(FsStorage));
        let path = dir.path().join("data-1");
        let (data, _) = create(&s, &path);
        let before = s.calls().len();
        data.ensure(MIN_EXTENT_PAGES - 2).unwrap(); // already reserved
        assert_eq!(s.calls().len(), before);
        data.ensure(2 * MIN_EXTENT_PAGES).unwrap(); // needs two more extents
        let reserves: Vec<_> = s.calls()[before..]
            .iter()
            .filter(|c| matches!(c, Call::Reserve { .. }))
            .cloned()
            .collect();
        assert_eq!(
            reserves,
            [Call::Reserve {
                path: path.clone(),
                offset: MIN_EXTENT_PAGES * PAGE_BYTES,
                len: 2 * MIN_EXTENT_PAGES * PAGE_BYTES,
            }]
        );
        assert_eq!(data.reserved_pages(), 3 * MIN_EXTENT_PAGES);
        for expected in 2..5 {
            assert_eq!(data.allocate().unwrap(), expected);
        }
        assert_eq!(data.unused_pages(), 3 * MIN_EXTENT_PAGES - 5);
    }

    #[test]
    fn ensure_enospc_has_no_side_effects_and_reads_continue() {
        let dir = crate::test_support::graph_dir();
        let s = FaultStorage::new(Box::new(FsStorage));
        let path = dir.path().join("data-1");
        let (data, sink) = create(&s, &path);
        s.set_space(0);
        let before = sink.snapshot();
        let err = data.ensure(MIN_EXTENT_PAGES).unwrap_err();
        assert!(err.is_no_space(), "{err}");
        assert_eq!(data.reserved_pages(), MIN_EXTENT_PAGES);
        assert_eq!(s.open(&path).unwrap().len().unwrap(), 64 << 20);
        assert_eq!(sink.snapshot().since(&before).to_string(), "-");
        // Pages already reserved can still be allocated, written and read.
        let p = data.allocate().unwrap();
        let mut buf = vec![0u8; PAGE_SIZE];
        page::init(&mut buf, PageType::Leaf, 3);
        page::seal(&mut buf, p);
        data.write_page(p, &buf).unwrap();
        let mut back = vec![0u8; PAGE_SIZE];
        data.read_page(p, &mut back).unwrap();
        assert_eq!(back, buf);
        data.read_page(0, &mut back).unwrap();
    }

    #[test]
    fn allocate_without_reserve_is_enospc() {
        let dir = crate::test_support::graph_dir();
        let (data, _) = create(&crate::test_support::NoFlush, &dir.path().join("data-1"));
        for _ in 2..MIN_EXTENT_PAGES {
            data.allocate().unwrap();
        }
        assert!(data.allocate().unwrap_err().is_no_space());
        assert_eq!(data.unused_pages(), 0);
    }

    #[test]
    fn writes_outside_reserved_space_are_refused() {
        let dir = crate::test_support::graph_dir();
        let (data, _) = create(&crate::test_support::NoFlush, &dir.path().join("data-1"));
        let buf = vec![0u8; PAGE_SIZE];
        assert!(matches!(
            data.write_page(MIN_EXTENT_PAGES, &buf),
            Err(Error::InvalidArgument(_))
        ));
    }

    #[test]
    fn checksum_and_io_failures_set_the_latch() {
        let dir = crate::test_support::graph_dir();
        let path = dir.path().join("data-1");
        let (data, _) = create(&crate::test_support::NoFlush, &path);
        let mut buf = vec![0u8; PAGE_SIZE];
        // Page 5 is reserved but was never written: zeros fail the checksum.
        assert!(matches!(
            data.read_page(5, &mut buf),
            Err(Error::Corruption(_))
        ));
        assert!(data.health.is_unusable());
        assert!(matches!(data.ensure(1), Err(Error::Unusable)));

        let s = FaultStorage::new(Box::new(FsStorage));
        let (data, _) = create(&s, &dir.path().join("data-2"));
        s.fail_sync_data(s.count(Kind::SyncData) + 1);
        assert!(matches!(data.sync(), Err(Error::Io(_))));
        assert!(data.health.is_unusable());
    }

    /// rmp #402: a reservation refused by a quota (`EDQUOT`) changes
    /// nothing and leaves the database usable, as `ENOSPC` does; one that a
    /// signal interrupts (`EINTR`) is made again; any other failure, and a
    /// failed sync of the extension, set the unusable latch.
    #[test]
    fn a_quota_or_an_interrupted_reserve_leaves_the_database_usable() {
        use crate::storage::fault::Fault;
        let dir = crate::test_support::graph_dir();
        let s = FaultStorage::new(Box::new(FsStorage));
        s.skip_device_sync();
        let next = |k| s.count(k) + 1;
        let (data, _) = create(&s, &dir.path().join("data-1"));
        s.fail_nth(Kind::Reserve, next(Kind::Reserve), Fault::Quota);
        let err = data.ensure(MIN_EXTENT_PAGES).unwrap_err();
        assert!(err.is_no_space(), "{err}");
        assert_eq!(data.reserved_pages(), MIN_EXTENT_PAGES);
        data.health.check().unwrap();
        s.fail_nth(Kind::Reserve, next(Kind::Reserve), Fault::Interrupted);
        data.ensure(MIN_EXTENT_PAGES).unwrap();
        assert_eq!(data.reserved_pages(), 2 * MIN_EXTENT_PAGES);
        s.fail_nth(Kind::Reserve, next(Kind::Reserve), Fault::Eio);
        assert!(matches!(
            data.ensure(2 * MIN_EXTENT_PAGES),
            Err(Error::Io(_))
        ));
        assert!(data.health.is_unusable());
        let (data, _) = create(&s, &dir.path().join("data-2"));
        s.fail_nth(Kind::SyncData, next(Kind::SyncData), Fault::Eio);
        assert!(data.ensure(MIN_EXTENT_PAGES).is_err());
        assert!(data.health.is_unusable());
        assert_eq!(data.reserved_pages(), MIN_EXTENT_PAGES);
    }

    /// rmp #379: an extension is durable once `ensure` returns: a power
    /// loss right after it keeps the file's new length.
    #[test]
    fn an_extension_survives_a_power_loss() {
        let dir = crate::test_support::graph_dir();
        let path = dir.path().join("data-1");
        let s = FaultStorage::new(Box::new(FsStorage));
        s.skip_device_sync();
        let (data, _) = create(&s, &path);
        s.sync_dir(dir.path()).unwrap();
        data.ensure(MIN_EXTENT_PAGES).unwrap();
        s.crash(Crash::DropAll).unwrap();
        assert_eq!(
            FsStorage.open(&path).unwrap().len().unwrap(),
            2 * MIN_EXTENT_PAGES * PAGE_BYTES
        );
    }

    /// TS-12 page number binding (#23): a valid image of page A written at
    /// page B's offset, as a misdirected write would, fails the read of B
    /// with corruption and sets the unusable latch.
    #[test]
    fn a_valid_image_of_another_page_fails_the_read_as_corruption() {
        let dir = crate::test_support::graph_dir();
        let (data, _) = create(&crate::test_support::NoFlush, &dir.path().join("data-1"));
        let (a, b) = (data.allocate().unwrap(), data.allocate().unwrap());
        let mut image_a = vec![0u8; PAGE_SIZE];
        page::init(&mut image_a, PageType::Leaf, 7);
        page::seal(&mut image_a, a);
        data.write_page(a, &image_a).unwrap();
        let mut back = vec![0u8; PAGE_SIZE];
        data.read_page(a, &mut back).unwrap();
        assert_eq!(back, image_a);
        data.write_page(b, &image_a).unwrap();
        let r = data.read_page(b, &mut back);
        assert!(matches!(r, Err(Error::Corruption(_))), "{r:?}");
        assert!(data.health.is_unusable());
        assert!(matches!(data.ensure(1), Err(Error::Unusable)));
    }

    /// TS-30 R9 (rmp #20) with the page number binding of TS-12 (#23): a
    /// misdirected write and a lost write of [`FaultStorage`] each look
    /// successful, and reads in the process see the written page, but after
    /// a crash the page checksum detects them. The misdirected image of A
    /// lands at B, where it is a valid image of A only: the read of B fails
    /// as corruption and sets the unusable latch, and A still holds what it
    /// held before. A lost first write of C leaves C's zeros, which fail the
    /// checksum. A lost write over an older valid image of the same page
    /// leaves that image, which no page checksum can tell from the newer
    /// one; it is not tested here.
    #[test]
    fn misdirected_and_lost_writes_are_detected_by_the_page_checksum() {
        let dir = crate::test_support::graph_dir();
        let path = dir.path().join("data-1");
        let s = FaultStorage::new(Box::new(FsStorage));
        s.skip_device_sync();
        let (data, _) = create(&s, &path);
        s.sync_dir(dir.path()).unwrap();
        let (a, b, c) = (
            data.allocate().unwrap(),
            data.allocate().unwrap(),
            data.allocate().unwrap(),
        );
        let image = |p: u64, fill: u8| {
            let mut buf = vec![0u8; PAGE_SIZE];
            page::init(&mut buf, PageType::Leaf, 7);
            buf[100..200].fill(fill);
            page::seal(&mut buf, p);
            buf
        };
        // B holds a durable valid image first, A none.
        data.write_page(b, &image(b, 1)).unwrap();
        data.sync().unwrap();
        let writes = s.count(Kind::WriteAt);
        s.misdirect_nth(writes + 1, (b - a) * PAGE_BYTES);
        s.lose_nth(writes + 2);
        data.write_page(a, &image(a, 2)).unwrap();
        data.write_page(c, &image(c, 3)).unwrap();
        // Before the crash, the process reads what it wrote.
        let mut back = vec![0u8; PAGE_SIZE];
        data.read_page(a, &mut back).unwrap();
        assert_eq!(back, image(a, 2));
        data.read_page(c, &mut back).unwrap();
        assert_eq!(back, image(c, 3));
        data.sync().unwrap();
        drop(data);
        s.crash(Crash::DropAll).unwrap();
        let reopen = || {
            Datafile::open(
                FsStorage.open(&path).unwrap(),
                Arc::default(),
                Arc::new(RecordingSink::default()),
            )
            .unwrap()
            .0
        };
        // B holds A's valid image: only the page number binding detects it.
        let data = reopen();
        data.read_page_unverified(b, &mut back).unwrap();
        assert!(page::verify(&back, a), "B holds A's misdirected image");
        let r = data.read_page(b, &mut back);
        assert!(matches!(r, Err(Error::Corruption(_))), "{r:?}");
        assert!(data.health.is_unusable());
        for p in [a, c] {
            let data = reopen();
            let r = data.read_page(p, &mut back);
            assert!(
                matches!(r, Err(Error::Corruption(_))),
                "page {p} reads back a write that was never durable: {r:?}"
            );
            assert!(data.health.is_unusable());
        }
    }

    #[test]
    fn open_rejects_bad_page_count() {
        let dir = crate::test_support::graph_dir();
        let path = dir.path().join("data-1");
        let (data, _) = create(&crate::test_support::NoFlush, &path);
        let mut buf = vec![0u8; PAGE_SIZE];
        Header {
            format_version: 1,
            free_list_head: 0,
            free_list_tail: 0,
            free_pages: 0,
            next_tree_id: 1,
            page_count: MIN_EXTENT_PAGES + 1,
            uuid: [7; 16],
        }
        .encode(&mut buf);
        data.write_page(0, &buf).unwrap();
        data.sync().unwrap();
        drop(data);
        let r = Datafile::open(
            FsStorage.open(&path).unwrap(),
            Arc::default(),
            Arc::new(RecordingSink::default()),
        );
        assert!(matches!(r, Err(Error::Corruption(_))));
    }
}
