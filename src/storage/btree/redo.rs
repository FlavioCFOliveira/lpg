//! Redo of a page record (TS-09 Records, TS-13 step 6): the change a WAL
//! record describes, applied to the page image it changed.
//!
//! A leaf record runs [`node::leaf_change`], the routine the write batch
//! ran, with every input taken from the record, so that `redo(before,
//! record) == after` byte for byte (TS-09 Determinism). An `FPI` restores
//! its image, as PostgreSQL restores a full-page image (`BLK_RESTORED`,
//! R-PG @ `71e406c` `src/backend/access/transam/xlogutils.c:425-436`), and
//! a leaf record re-runs the leaf routine as PostgreSQL's B-tree insert redo
//! re-runs `PageAddItem` (`src/backend/access/nbtree/nbtxlog.c:177-187`).
//! In every case the page LSN becomes the record's end LSN. The page rule,
//! which skips a record the page already holds, is the caller's
//! ([`crate::storage::recovery`]).

use super::node::{self, Applied, Encoder, Entries};
use crate::storage::page;
use crate::storage::wal::record::{HDR_FIELDS, Record};

/// Scratch buffers of redo, kept between records.
#[derive(Default)]
pub(crate) struct Scratch {
    es: Entries,
    enc: Encoder,
}

/// Applies the page record `rec`, whose end LSN is `end`, to `page`, the
/// image of the page it names. Returns a description of the mismatch if
/// the record cannot apply: a leaf record whose leaf is malformed or whose
/// change does not apply in place, or a record that changes no page.
///
/// # Errors
///
/// The mismatch, which the caller reports as corruption.
pub(crate) fn redo(
    page: &mut [u8],
    rec: &Record<'_>,
    end: u64,
    s: &mut Scratch,
) -> Result<(), String> {
    match *rec {
        Record::Fpi { image, .. } => page.copy_from_slice(image),
        Record::Leaf {
            freeze,
            key,
            change,
            ..
        } => match node::leaf_change(page, key, change, &mut s.es, &mut s.enc, freeze) {
            Some(Applied::Done(_)) => {}
            Some(other) => return Err(format!("leaf record does not apply in place: {other:?}")),
            None => return Err("leaf record on a malformed leaf".into()),
        },
        Record::HdrSet { field, value } => {
            let at = HDR_FIELDS + 8 * usize::from(field);
            page[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        Record::Commit { .. }
        | Record::StatsDelta { .. }
        | Record::Logical { .. }
        | Record::LTree { .. }
        | Record::LDone { .. } => {
            return Err("not a page record".into());
        }
    }
    page::set_lsn(page, end);
    Ok(())
}

#[cfg(test)]
mod tests;
