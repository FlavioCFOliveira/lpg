//! The WAL's open group (TS-09; rmp #122): appending encoded records to
//! the group buffer, as a committer does under the commit latch, for leaf
//! records and full-page images. Group commit, the full-page rule of a
//! whole commit, checkpoints and recovery go through
//! [`super::engine::Engine`].

use crate::storage::btree::node::{Change, Stamps, Value};
use crate::storage::page::PAGE_SIZE;
use crate::storage::wal::record::Encoded;
use crate::storage::wal::{Counters, FRAME_SIZE, OpenGroup};

/// Bytes of a full page image's payload.
pub const PAGE: usize = PAGE_SIZE;

/// An open group with a buffer of a fixed number of frames. When a record
/// does not fit, the group is replaced by an empty one with a new buffer
/// (counted in [`Group::resets`]); the WAL would write the full frames
/// instead.
pub struct Group {
    g: OpenGroup,
    cap: usize,
    resets: u64,
}

impl std::fmt::Debug for Group {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Group")
            .field("cap", &self.cap)
            .field("resets", &self.resets)
            .finish_non_exhaustive()
    }
}

impl Group {
    /// An empty group of `frames` frame slots (at least 4).
    #[must_use]
    pub fn new(frames: usize) -> Group {
        let cap = frames.max(4);
        Group {
            g: Self::empty(cap),
            cap,
            resets: 0,
        }
    }

    fn empty(cap: usize) -> OpenGroup {
        OpenGroup::new(
            0,
            0,
            Vec::with_capacity(cap * FRAME_SIZE),
            cap,
            Counters::default(),
        )
    }

    fn append(&mut self, rec: &Encoded<'_>) -> u64 {
        if !self.g.has_room(rec.len()) {
            self.g = Self::empty(self.cap);
            self.resets += 1;
        }
        self.g.append(rec)
    }

    /// Appends the `LEAF_PUT` record of an unstamped inline `value` for
    /// `key` in leaf `page`; returns its end LSN in the group.
    pub fn append_leaf(&mut self, page: u64, key: &[u8], value: &[u8]) -> u64 {
        let rec = Encoded::leaf(
            page,
            0,
            key,
            Change::Put(Value::Inline(value), Stamps::NONE),
        );
        self.append(&rec)
    }

    /// Appends the `FPI` record of `image` ([`PAGE`] bytes) for `page`;
    /// returns its end LSN in the group.
    ///
    /// # Panics
    ///
    /// If `image` is not [`PAGE`] bytes long.
    pub fn append_fpi(&mut self, page: u64, image: &[u8]) -> u64 {
        assert_eq!(image.len(), PAGE, "a full page image is one page");
        let rec = Encoded::fpi(page, image);
        self.append(&rec)
    }

    /// Bytes the record of an unstamped inline `value` for `key` takes.
    #[must_use]
    pub fn leaf_record_len(key: &[u8], value: &[u8]) -> usize {
        Encoded::leaf(0, 0, key, Change::Put(Value::Inline(value), Stamps::NONE)).len()
    }

    /// Groups replaced because a record did not fit.
    #[must_use]
    pub fn resets(&self) -> u64 {
        self.resets
    }
}
