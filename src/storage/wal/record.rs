//! WAL records (TS-09 Records): the variable-length records a group's
//! frames carry as one byte stream.
//!
//! Every record starts with its length, a `u32` that counts the whole
//! record, and its kind, a `u8`; a page record then holds its page number,
//! a `u64`. Integers are little-endian.
//!
//! | Kind | Code | Body after the header |
//! |---|---|---|
//! | `FPI` | 1 | page, the 8 192-byte page image |
//! | `LEAF_PUT` | 2 | page, freeze horizon, `created`, `deleted`, flags (bit 0 version entry, bit 1 overflow), key length (`u16`), then the value length (`u16`) for an inline value or the value length and first overflow page (`u64` each), then the key, then the inline value |
//! | `LEAF_DEL` | 3 | page, freeze horizon, key length (`u16`), key |
//! | `LEAF_STAMP` | 4 | page, freeze horizon, `deleted`, key length (`u16`), key |
//! | `HDR_SET` | 5 | page (0), field (`u8`: 0 free-list head, 1 next tree identifier, 2 page count, 3 free-list tail, 4 free pages), value (`u64`) |
//! | `STATS_DELTA` | 6 | flags (`u8`, bit 0 save marker), commit timestamp (a marker's: S), then the items, at most [`STATS_ITEMS_MAX`] bytes ([`crate::catalog::stats::records`]) |
//! | `L_PUT` | 7 | tree, stamp (0 or the commit timestamp), key length (`u16`), value length (`u32`), offset of this part in the value (`u32`), key, part of the value |
//! | `L_DEL` | 8 | tree, stamp (0: remove the entry; else set this delete stamp), key length (`u16`), key |
//! | `L_DONE` | 9 | the commit timestamp of a large commit whose apply ended |
//! | `COMMIT` | 10 | first and last commit timestamps, next element, catalog-object and token identifiers, flags (`u8`, bit 0 large) |
//! | `L_TREE` | 11 | tree identifier, key kind (`u8`: 0 prefix, 1 fields) of a tree a large commit creates |
//!
//! `L_PUT`, `L_DEL` and `L_TREE` are the logical records of a large commit
//! (TS-16 Large path), in its own group, before its `COMMIT` record (flag
//! bit 0); a value longer than one record allows is split into parts in
//! consecutive `L_PUT` records. Redo applies none of them to a page; a
//! large commit without its `L_DONE` is re-applied from them after redo
//! (TS-13).
//!
//! **Placement.** A record's 5-byte header never spans two frames: when
//! fewer than 5 bytes are left in a frame, they stay zero and the record
//! starts in the next frame. A zero length marks those bytes, and the rest
//! of a frame, as padding. The `COMMIT` record never spans frames: it
//! starts the next frame when it does not fit. Its body is fixed, so it
//! can be found from the commit frame's header (`wal.rs`). This is
//! LevelDB's rule of never leaving a header in the last bytes of a block,
//! which it fills with zeros (R-LEVELDB @ `2946558` `db/log_writer.cc:46-57`).

use crate::storage::btree::node::{Change, Stamps, Value};
use crate::storage::page::PAGE_SIZE;

/// `FPI`: a whole page image.
pub(crate) const FPI: u8 = 1;
/// `LEAF_PUT`: one entry put into a leaf that did not split.
pub(crate) const LEAF_PUT: u8 = 2;
/// `LEAF_DEL`: one entry removed from a leaf that did not split.
pub(crate) const LEAF_DEL: u8 = 3;
/// `LEAF_STAMP`: one delete stamp set in a leaf that did not split.
pub(crate) const LEAF_STAMP: u8 = 4;
/// `HDR_SET`: one field of page 0.
pub(crate) const HDR_SET: u8 = 5;
/// `STATS_DELTA`: a commit's statistics changes, or a statistics save's
/// marker (TS-17); collected by redo, not applied to a page.
pub(crate) const STATS_DELTA: u8 = 6;
/// `L_PUT`: a large commit's put, or one part of it.
pub(crate) const L_PUT: u8 = 7;
/// `L_DEL`: a large commit's delete or delete stamp.
pub(crate) const L_DEL: u8 = 8;
/// `L_DONE`: the end of a large commit's apply.
pub(crate) const L_DONE: u8 = 9;
/// `COMMIT`: the commit record of a group.
pub(crate) const COMMIT: u8 = 10;
/// `L_TREE`: a tree a large commit creates.
pub(crate) const L_TREE: u8 = 11;
/// Flag bit of a `COMMIT` record: the group is a large commit's.
pub(crate) const COMMIT_LARGE: u8 = 1;
/// Bytes of an `L_PUT` record before its key.
pub(crate) const L_PUT_HEAD: usize = HEADER + 8 + 8 + 2 + 4 + 4;

/// Bytes of a record header: length and kind.
pub(crate) const HEADER: usize = 5;
/// Bytes of a page record's header: length, kind and page number.
pub(crate) const PAGE_HEADER: usize = HEADER + 8;
/// Bytes of an `FPI` record, the longest record.
pub(crate) const FPI_LEN: usize = PAGE_HEADER + PAGE_SIZE;
/// The longest record (TS-13 step 6: recovery holds one record).
pub(crate) const MAX_RECORD: usize = FPI_LEN;
/// Bytes of a `COMMIT` record.
pub(crate) const COMMIT_LEN: usize = HEADER + 5 * 8 + 1;
/// Bytes of an `HDR_SET` record.
pub(crate) const HDR_LEN: usize = PAGE_HEADER + 1 + 8;
/// Offset in page 0 of `HDR_SET` field 0; field `i` is the `u64` at
/// `HDR_FIELDS + 8 i` ([`crate::storage::datafile::Header::write_fields`]).
pub(crate) const HDR_FIELDS: usize = 40;
/// Number of `HDR_SET` fields.
pub(crate) const HDR_COUNT: u8 = 5;
/// Bytes of a `STATS_DELTA` record's fixed fields: header, flags and
/// commit timestamp.
pub(crate) const STATS_HEAD: usize = HEADER + 1 + 8;
/// The most item bytes one `STATS_DELTA` record holds: 8 191, which keeps
/// the record within [`MAX_RECORD`].
pub(crate) const STATS_ITEMS_MAX: usize = MAX_RECORD - STATS_HEAD;
const STATS_SAVED: u8 = 1;

const FLAG_VERSION: u8 = 1;
const FLAG_OVERFLOW: u8 = 2;

/// A decoded record, borrowing its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Record<'a> {
    /// `FPI`.
    Fpi {
        /// The page.
        page: u64,
        /// Its image after the change.
        image: &'a [u8],
    },
    /// `LEAF_PUT`, `LEAF_DEL` or `LEAF_STAMP`.
    Leaf {
        /// The leaf.
        page: u64,
        /// The freeze horizon of the batch.
        freeze: u64,
        /// The key.
        key: &'a [u8],
        /// The change.
        change: Change<'a>,
    },
    /// `HDR_SET`.
    HdrSet {
        /// The field number.
        field: u8,
        /// Its value.
        value: u64,
    },
    /// `STATS_DELTA`.
    StatsDelta {
        /// A statistics save's marker rather than a commit's changes.
        saved: bool,
        /// The commit timestamp; a marker's S.
        ts: u64,
        /// The items.
        items: &'a [u8],
    },
    /// `COMMIT`.
    Commit {
        /// First commit timestamp of the group.
        first_ts: u64,
        /// The counters after the group.
        counters: super::Counters,
        /// Flags; bit 0: a large commit (rmp #87).
        flags: u8,
    },
    /// `L_PUT` or `L_DEL`.
    Logical {
        /// The tree.
        tree: u64,
        /// The stamp: 0, or the commit timestamp.
        stamp: u64,
        /// A put (`L_PUT`) rather than a delete.
        put: bool,
        /// The key.
        key: &'a [u8],
        /// A put's whole value length.
        total: u32,
        /// The offset of `part` in the value.
        offset: u32,
        /// This record's part of the value.
        part: &'a [u8],
    },
    /// `L_TREE`.
    LTree {
        /// The tree identifier.
        id: u64,
        /// Its key kind: 0 prefix, 1 fields.
        keys: u8,
    },
    /// `L_DONE`.
    LDone {
        /// The large commit's timestamp.
        ts: u64,
    },
}

impl Record<'_> {
    /// The page a page record changes.
    pub(crate) fn page(&self) -> Option<u64> {
        match *self {
            Record::Fpi { page, .. } | Record::Leaf { page, .. } => Some(page),
            Record::HdrSet { .. } => Some(0),
            Record::Commit { .. }
            | Record::StatsDelta { .. }
            | Record::Logical { .. }
            | Record::LTree { .. }
            | Record::LDone { .. } => None,
        }
    }
}

/// An encoded record: a fixed head (header and fixed fields) and up to two
/// borrowed tails (key and inline value, or the page image), so that no
/// record is copied before it reaches the open group's buffer.
pub(crate) struct Encoded<'a> {
    head: [u8; 64],
    head_len: usize,
    tails: [&'a [u8]; 2],
}

impl<'a> Encoded<'a> {
    fn start(kind: u8, page: Option<u64>) -> Encoded<'a> {
        let mut e = Encoded {
            head: [0; 64],
            head_len: HEADER,
            tails: [&[], &[]],
        };
        e.head[4] = kind;
        if let Some(p) = page {
            e.push(&p.to_le_bytes());
        }
        e
    }

    fn push(&mut self, b: &[u8]) {
        self.head[self.head_len..self.head_len + b.len()].copy_from_slice(b);
        self.head_len += b.len();
    }

    fn finish(mut self) -> Encoded<'a> {
        let len = u32::try_from(self.len()).expect("a record is shorter than 4 GiB");
        self.head[..4].copy_from_slice(&len.to_le_bytes());
        self
    }

    /// Total bytes of the record.
    pub(crate) fn len(&self) -> usize {
        self.head_len + self.tails[0].len() + self.tails[1].len()
    }

    /// The record's bytes, in order.
    pub(crate) fn parts(&self) -> [&[u8]; 3] {
        [&self.head[..self.head_len], self.tails[0], self.tails[1]]
    }

    /// The bytes of the record in one buffer (tests).
    #[cfg(test)]
    pub(crate) fn to_vec(&self) -> Vec<u8> {
        self.parts().concat()
    }

    /// `FPI` of `page` with image `image`.
    pub(crate) fn fpi(page: u64, image: &'a [u8]) -> Encoded<'a> {
        debug_assert_eq!(image.len(), PAGE_SIZE);
        let mut e = Encoded::start(FPI, Some(page));
        e.tails[0] = image;
        e.finish()
    }

    /// The leaf record of `change` to `key` in leaf `page`, made by a batch
    /// with freeze horizon `freeze`.
    pub(crate) fn leaf(page: u64, freeze: u64, key: &'a [u8], change: Change<'a>) -> Encoded<'a> {
        let klen = u16::try_from(key.len()).expect("keys are at most 1 024 bytes");
        let mut e;
        match change {
            Change::Put(value, stamps) => {
                e = Encoded::start(LEAF_PUT, Some(page));
                e.push(&freeze.to_le_bytes());
                e.push(&stamps.created.to_le_bytes());
                e.push(&stamps.deleted.to_le_bytes());
                let mut flags = if stamps.version { FLAG_VERSION } else { 0 };
                match value {
                    Value::Inline(v) => {
                        e.push(&[flags]);
                        e.push(&klen.to_le_bytes());
                        let vlen = u16::try_from(v.len()).expect("inline values are short");
                        e.push(&vlen.to_le_bytes());
                        e.tails = [key, v];
                    }
                    Value::Overflow { len, first } => {
                        flags |= FLAG_OVERFLOW;
                        e.push(&[flags]);
                        e.push(&klen.to_le_bytes());
                        e.push(&len.to_le_bytes());
                        e.push(&first.to_le_bytes());
                        e.tails[0] = key;
                    }
                }
            }
            Change::Delete => {
                e = Encoded::start(LEAF_DEL, Some(page));
                e.push(&freeze.to_le_bytes());
                e.push(&klen.to_le_bytes());
                e.tails[0] = key;
            }
            Change::Restamp(deleted) => {
                e = Encoded::start(LEAF_STAMP, Some(page));
                e.push(&freeze.to_le_bytes());
                e.push(&deleted.to_le_bytes());
                e.push(&klen.to_le_bytes());
                e.tails[0] = key;
            }
        }
        e.finish()
    }

    /// `HDR_SET` of field `field` of page 0 to `value`.
    pub(crate) fn hdr_set(field: u8, value: u64) -> Encoded<'a> {
        debug_assert!(field < HDR_COUNT);
        let mut e = Encoded::start(HDR_SET, Some(0));
        e.push(&[field]);
        e.push(&value.to_le_bytes());
        e.finish()
    }

    /// `STATS_DELTA` at commit timestamp `ts` with `items`, at most
    /// [`STATS_ITEMS_MAX`] bytes; with `saved`, a save marker at S `ts`.
    pub(crate) fn stats_delta(saved: bool, ts: u64, items: &'a [u8]) -> Encoded<'a> {
        debug_assert!(items.len() <= STATS_ITEMS_MAX);
        let mut e = Encoded::start(STATS_DELTA, None);
        e.push(&[if saved { STATS_SAVED } else { 0 }]);
        e.push(&ts.to_le_bytes());
        e.tails[0] = items;
        e.finish()
    }

    /// `L_PUT` of part `part`, at `offset`, of a value of `total` bytes put
    /// under `key` in `tree` with stamp `stamp`.
    pub(crate) fn l_put(
        tree: u64,
        stamp: u64,
        key: &'a [u8],
        total: u32,
        offset: u32,
        part: &'a [u8],
    ) -> Encoded<'a> {
        let mut e = Encoded::start(L_PUT, None);
        e.push(&tree.to_le_bytes());
        e.push(&stamp.to_le_bytes());
        e.push(
            &u16::try_from(key.len())
                .expect("keys are short")
                .to_le_bytes(),
        );
        e.push(&total.to_le_bytes());
        e.push(&offset.to_le_bytes());
        e.tails = [key, part];
        e.finish()
    }

    /// `L_DEL` of `key` in `tree` with stamp `stamp`.
    pub(crate) fn l_del(tree: u64, stamp: u64, key: &'a [u8]) -> Encoded<'a> {
        let mut e = Encoded::start(L_DEL, None);
        e.push(&tree.to_le_bytes());
        e.push(&stamp.to_le_bytes());
        e.push(
            &u16::try_from(key.len())
                .expect("keys are short")
                .to_le_bytes(),
        );
        e.tails[0] = key;
        e.finish()
    }

    /// `L_TREE` of tree `id` with key kind `keys`.
    pub(crate) fn l_tree(id: u64, keys: u8) -> Encoded<'a> {
        let mut e = Encoded::start(L_TREE, None);
        e.push(&id.to_le_bytes());
        e.push(&[keys]);
        e.finish()
    }

    /// `L_DONE` of the large commit at `ts`.
    pub(crate) fn l_done(ts: u64) -> Encoded<'a> {
        let mut e = Encoded::start(L_DONE, None);
        e.push(&ts.to_le_bytes());
        e.finish()
    }

    /// The `COMMIT` record.
    pub(crate) fn commit(first_ts: u64, c: &super::Counters, flags: u8) -> Encoded<'a> {
        let mut e = Encoded::start(COMMIT, None);
        e.push(&first_ts.to_le_bytes());
        e.push(&c.commit_ts.to_le_bytes());
        e.push(&c.next_element_id.to_le_bytes());
        e.push(&c.next_catalog_id.to_le_bytes());
        e.push(&c.next_token_id.to_le_bytes());
        e.push(&[flags]);
        e.finish()
    }
}

/// A little-endian reader over a record's bytes.
struct Cursor<'a> {
    b: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.b.len() < n {
            return None;
        }
        let (a, rest) = self.b.split_at(n);
        self.b = rest;
        Some(a)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
}

/// The length a record header at the start of `b` (at least [`HEADER`]
/// bytes) declares; 0 marks padding.
pub(crate) fn declared_len(b: &[u8]) -> usize {
    u32::from_le_bytes(b[..4].try_into().expect("4-byte field")) as usize
}

/// Decodes `b`, exactly one whole record, or `None` if it is malformed: a
/// wrong length, an unknown kind, or a body that does not match its kind.
pub(crate) fn decode(b: &[u8]) -> Option<Record<'_>> {
    if b.len() < HEADER || declared_len(b) != b.len() {
        return None;
    }
    let kind = b[4];
    let mut c = Cursor { b: &b[HEADER..] };
    let r = match kind {
        FPI => {
            let page = c.u64()?;
            Record::Fpi {
                page,
                image: c.take(PAGE_SIZE)?,
            }
        }
        LEAF_PUT => {
            let page = c.u64()?;
            let freeze = c.u64()?;
            let created = c.u64()?;
            let deleted = c.u64()?;
            let flags = c.u8()?;
            if flags & !(FLAG_VERSION | FLAG_OVERFLOW) != 0 {
                return None;
            }
            let klen = usize::from(c.u16()?);
            let stamps = Stamps {
                created,
                deleted,
                version: flags & FLAG_VERSION != 0,
            };
            if flags & FLAG_OVERFLOW != 0 {
                let len = c.u64()?;
                let first = c.u64()?;
                Record::Leaf {
                    page,
                    freeze,
                    key: c.take(klen)?,
                    change: Change::Put(Value::Overflow { len, first }, stamps),
                }
            } else {
                let vlen = usize::from(c.u16()?);
                let key = c.take(klen)?;
                Record::Leaf {
                    page,
                    freeze,
                    key,
                    change: Change::Put(Value::Inline(c.take(vlen)?), stamps),
                }
            }
        }
        LEAF_DEL => {
            let page = c.u64()?;
            let freeze = c.u64()?;
            let klen = usize::from(c.u16()?);
            Record::Leaf {
                page,
                freeze,
                key: c.take(klen)?,
                change: Change::Delete,
            }
        }
        LEAF_STAMP => {
            let page = c.u64()?;
            let freeze = c.u64()?;
            let deleted = c.u64()?;
            let klen = usize::from(c.u16()?);
            Record::Leaf {
                page,
                freeze,
                key: c.take(klen)?,
                change: Change::Restamp(deleted),
            }
        }
        HDR_SET => {
            if c.u64()? != 0 {
                return None;
            }
            let field = c.u8()?;
            if field >= HDR_COUNT {
                return None;
            }
            Record::HdrSet {
                field,
                value: c.u64()?,
            }
        }
        COMMIT => {
            let first_ts = c.u64()?;
            let counters = super::Counters {
                commit_ts: c.u64()?,
                next_element_id: c.u64()?,
                next_catalog_id: c.u64()?,
                next_token_id: c.u64()?,
            };
            Record::Commit {
                first_ts,
                counters,
                flags: c.u8()?,
            }
        }
        STATS_DELTA => {
            let flags = c.u8()?;
            if flags & !STATS_SAVED != 0 {
                return None;
            }
            let ts = c.u64()?;
            if c.b.len() > STATS_ITEMS_MAX {
                return None;
            }
            return Some(Record::StatsDelta {
                saved: flags == STATS_SAVED,
                ts,
                items: c.b,
            });
        }
        L_PUT | L_DEL => {
            let tree = c.u64()?;
            let stamp = c.u64()?;
            let klen = usize::from(c.u16()?);
            if kind == L_DEL {
                Record::Logical {
                    tree,
                    stamp,
                    put: false,
                    key: c.take(klen)?,
                    total: 0,
                    offset: 0,
                    part: &[],
                }
            } else {
                let total = u32::from_le_bytes(c.take(4)?.try_into().ok()?);
                let offset = u32::from_le_bytes(c.take(4)?.try_into().ok()?);
                let key = c.take(klen)?;
                let part = c.b;
                c.b = &[];
                if u64::from(offset) + part.len() as u64 > u64::from(total) {
                    return None;
                }
                Record::Logical {
                    tree,
                    stamp,
                    put: true,
                    key,
                    total,
                    offset,
                    part,
                }
            }
        }
        L_TREE => {
            let id = c.u64()?;
            let keys = c.u8()?;
            if keys > 1 {
                return None;
            }
            Record::LTree { id, keys }
        }
        L_DONE => Record::LDone { ts: c.u64()? },
        _ => return None,
    };
    c.b.is_empty().then_some(r)
}
