//! The test-only format 0 (TS-28, rmp #19) and its step to the current
//! format, shared by the migration tests and the benchmark framework's
//! migration micro-benchmark (feature `bench`, rmp #122).
//!
//! Format 0 is the current format less the page number binding of task
//! #23 (TS-12), the smallest page-format difference, and less the database
//! UUID in page 0 (rmp #489). It stands for the format before the current
//! one; the real format 1 has no migration (rmp #75). Its page checksum is the CRC-32C of bytes 4 to 8 191 alone.

use std::io;
use std::path::Path;

use super::{Formats, Step};
use crate::storage::control::{SLOT_SIZE, decode, encode};
use crate::storage::datafile::Header;
use crate::storage::engine::{CONTROL, FORMAT_VERSION, data_name};
use crate::storage::error::{Error, Result};
use crate::storage::page::{self, PAGE_BYTES, PAGE_SIZE};
use crate::storage::{Storage, StorageFile};

/// Whether page image `p` passes the format-0 check.
pub(crate) fn verify0(p: &[u8], _page_no: u64) -> bool {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]]) == crc32c::crc32c(&p[4..])
}

/// Format 0 to the current one needs no change of the page body: the
/// caller seals each page with the current checksum.
pub(crate) fn convert0(_p: &mut [u8], _page_no: u64) {}

/// The formats of a test or benchmark build: format 0 and its step to the
/// current format.
pub(crate) const TEST_FORMATS: Formats = Formats {
    current: FORMAT_VERSION,
    steps: &[Step {
        from: 0,
        stamp_only: false,
        verify: verify0,
        convert: convert0,
    }],
    crate_versions: &[
        (0, "0.0.9-test"),
        (FORMAT_VERSION, env!("CARGO_PKG_VERSION")),
    ],
};

/// Rewrites the cleanly closed current-format database at `dir` in format
/// 0: every page below the page count gets the format-0 checksum, page 0
/// and both `CONTROL` slots format version 0. Each page must pass its
/// current checksum first, so the database was intact.
///
/// # Errors
///
/// [`Error::Corruption`] for a page that fails its current checksum or a
/// `CONTROL` without a valid slot; [`Error::Io`].
pub(crate) fn downgrade(dir: &Path, s: &dyn Storage) -> Result<()> {
    rewrite(dir, s, 0, |p, _| {
        let crc = crc32c::crc32c(&p[4..]);
        p[0..4].copy_from_slice(&crc.to_le_bytes());
    })
}

/// Rewrites the cleanly closed current-format database at `dir` as one of
/// format 3: the version fields and page 0 without the database UUID, since
/// the other pages of both formats are the same. The trailers of its WAL
/// segments stay: format 3 did not read those bytes.
///
/// # Errors
///
/// As [`downgrade`].
#[cfg(test)]
pub(crate) fn downgrade_to_3(dir: &Path, s: &dyn Storage) -> Result<()> {
    rewrite(dir, s, 3, page::seal)
}

/// Sets format version `to` in page 0 and in both `CONTROL` slots, clears
/// the database UUID of page 0, which no format before 4 holds, and seals
/// every page with `seal`.
fn rewrite(dir: &Path, s: &dyn Storage, to: u32, seal: fn(&mut [u8], u64)) -> Result<()> {
    let control = s.open(&dir.join(CONTROL))?;
    let mut both = vec![0u8; 2 * SLOT_SIZE];
    read_full(&*control, &mut both, 0)?;
    let g = (0..2)
        .filter_map(|i| decode(&both[i * SLOT_SIZE..(i + 1) * SLOT_SIZE]))
        .max_by_key(|&(_, seq)| seq)
        .ok_or_else(|| Error::Corruption("no valid CONTROL slot".to_owned()))?
        .0
        .generation;
    let data = s.open(&dir.join(data_name(g)))?;
    let mut p0 = vec![0u8; PAGE_SIZE];
    read_full(&*data, &mut p0, 0)?;
    let pages = Header::decode(&p0)?.page_count;
    let mut buf = vec![0u8; PAGE_SIZE];
    for p in 0..pages {
        read_full(&*data, &mut buf, p * PAGE_BYTES)?;
        if !page::verify(&buf, p) {
            return Err(Error::Corruption(format!("page {p} is not intact")));
        }
        if p == 0 {
            buf[32..36].copy_from_slice(&to.to_le_bytes());
            buf[80..96].fill(0);
        }
        seal(&mut buf, p);
        data.write_at(&buf, p * PAGE_BYTES)?;
    }
    data.sync_data()?;
    for i in 0..2 {
        let slot = &mut both[i * SLOT_SIZE..(i + 1) * SLOT_SIZE];
        if let Some((mut c, seq)) = decode(slot) {
            c.format_version = to;
            slot.copy_from_slice(&encode(&c, seq));
        }
    }
    control.write_at(&both, 0)?;
    control.sync_data()?;
    Ok(())
}

/// The format version the authoritative `CONTROL` slot of the closed
/// database at `dir` records.
///
/// # Errors
///
/// As `ControlSlots::open`; [`Error::Io`].
#[cfg(feature = "bench")]
pub(crate) fn format_version(dir: &Path, s: &dyn Storage) -> Result<u32> {
    let f = s.open(&dir.join(CONTROL))?;
    let health = crate::sync::Arc::new(crate::storage::error::Health::default());
    Ok(
        crate::storage::control::ControlSlots::open(f, health, &super::NullSink)?
            .current()
            .format_version,
    )
}

/// Fills `buf` from `at`, failing on a short file.
fn read_full(f: &dyn StorageFile, buf: &mut [u8], at: u64) -> Result<()> {
    let n = f.read_at(buf, at)?;
    if n == buf.len() {
        Ok(())
    } else {
        Err(Error::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "a short read of a database file",
        )))
    }
}
