//! Layouts of B+tree pages (TS-05, TS-06): leaves, inner pages and overflow
//! pages.
//!
//! Every tree page starts with the page header ([`page::HEADER_LEN`] bytes)
//! and then these fields, integers little-endian:
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 24 | 1 | flags: bit 0 = deleted (TS-05 Underflow); bit 1 = field-delta keys ([`Keys::Fields`]) |
//! | 25 | 1 | level: 0 for a leaf, child level + 1 for an inner page |
//! | 26 | 2 | count: entries of a leaf, keys of an inner page |
//! | 28 | 2 | restart points of a leaf; 0 in an inner page |
//! | 30 | 2 | end of the entry stream of a leaf; 0 in an inner page |
//! | 32 | 8 | right sibling (0: none, the right-most page of its level) |
//! | 40 | 2 | high-key length ([`NO_HIGH_KEY`]: none, the upper bound is +∞) |
//! | 42 | 8 | inner page: left-most child; leaf: 0 |
//! | 50 | … | high key, then the page body |
//!
//! **Leaf** (TS-06 compressed leaves, the LevelDB block format, R-LEVELDB
//! `table/block_builder.cc:5-27`). After the high key comes a stream of
//! entries in key order. Entry `i` is a restart point when `i % 16 == 0`:
//! it stores its whole key. Every other entry stores the length of the
//! prefix it shares with the previous key and only the rest. Each entry is
//! `shared` varint, `unshared` varint, `tag` varint, the entry's stamps, the
//! `unshared` key bytes, then the value. The tag is `value_len << 4 | bits`
//! (TS-06 Stamp encoding, format version 2): bit 0 marks a value in an
//! overflow chain, bit 1 a present `created_ts`, bit 2 a present
//! `deleted_ts`, bit 3 a version entry (TS-06 Version entries, rmp #77).
//! Present stamps follow the tag as varints, `created_ts` first; a present
//! stamp is never 0. An inline value's bytes follow the key; a value in an
//! overflow chain is followed by the first overflow page as 8 bytes.
//! Unstamped trees never set bits 1 to 3. The offsets of the
//! restart points are `u16`s at the end of the page, restart `i` at
//! `PAGE_SIZE - 2 * (i + 1)`, so adding a restart point never moves the
//! others.
//!
//! **Field-delta keys** (TS-06: "in the adjacency tree, the other entries
//! store their key fields as deltas from the previous key, with integers as
//! varints", M-LAYOUT layout B). A leaf with flag bit 1 holds adjacency
//! keys ([`ADJ_KEY_LEN`] bytes: node, direction, edge type, neighbour, edge
//! id, big-endian). Its restart points store their whole key as above
//! (`shared` 0). Every other entry stores, in the `shared` slot, a code and,
//! in the `unshared` bytes, the fields that differ from the previous key:
//! code 0 stores the whole key (a key of another shape); otherwise bit 1 of
//! the code marks the same node and bit 2 the same direction and edge type,
//! and the bytes are, as varints, the node delta unless the node is the
//! same, `edge_type << 1 | direction` unless both are the same, the
//! neighbour as a delta when node, direction and edge type are the same and
//! whole otherwise, then the edge id. Layout B packs the same fields behind
//! one flag byte (`docs/evidence/layout-bench/src/adj.rs:136-177`); here the
//! `unshared` length and the tag keep the generic entry header, about two
//! bytes more per entry.
//!
//! **Inner page** (slotted). After the high key comes one `u16` slot per
//! key, in key order, each the offset of a cell; cells are packed from the
//! end of the page downwards. A cell is the key length (`u16`), the key and
//! the child page (`u64`). With keys `k1 < … < kn` and children
//! `c0 (left-most), c1, …, cn`, child `ci` holds the keys in `[ki, ki+1)`,
//! with `k0` and `kn+1` the page's own bounds.
//!
//! **Overflow page.** After the page header: the next page of the chain
//! (`u64`, 0 at the end) and the bytes held (`u32`), then the bytes.
//!
//! Decoders return `None` on malformed bytes, so a page that passes its
//! checksum but breaks the format is reported as corruption, never a panic.

use std::cmp::Ordering;
use std::ops::Range;

use crate::storage::page::{self, HEADER_LEN, PAGE_SIZE, PageType};

/// Upper bound of a key, in bytes (TS-05).
pub(crate) const MAX_KEY: usize = 1024;
/// Longest value kept inline; a longer one goes to an overflow chain
/// (TS-05: above 2 048 bytes).
pub(crate) const MAX_INLINE: usize = 2048;
/// Entries per restart group (TS-06; LevelDB `block_restart_interval`).
pub(crate) const RESTART_INTERVAL: usize = 16;
/// The "no page" link value. Page 0 is the header page, never a tree page.
pub(crate) const NONE: u64 = 0;
/// High-key length meaning "no high key" (+∞).
const NO_HIGH_KEY: u16 = u16::MAX;
const DELETED: u8 = 1;
/// Flag of a leaf whose keys are field-delta adjacency keys.
const FIELD_KEYS: u8 = 2;

/// Bytes of an adjacency key (TS-06): node (8), direction (1), edge type
/// (8), neighbour (8), edge identifier (8), each big-endian.
pub(crate) const ADJ_KEY_LEN: usize = 33;

/// How a leaf stores the keys of its entries that are not restart points
/// (TS-06 Compressed leaves). Set per tree when the tree is created and
/// carried by every leaf of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Keys {
    /// Byte-string keys: the prefix shared with the previous key, then the
    /// rest (every tree but adjacency trees).
    #[default]
    Prefix,
    /// Adjacency keys: fields as varint deltas from the previous key.
    Fields,
}

const FLAGS: usize = HEADER_LEN;
const LEVEL: usize = 25;
const COUNT: usize = 26;
const RESTARTS: usize = 28;
const DATA_END: usize = 30;
const RIGHT: usize = 32;
const HK_LEN: usize = 40;
const LEFTMOST: usize = 42;
/// First byte after the fixed fields: the high key starts here.
pub(crate) const BODY: usize = 50;

/// Bytes of a page that hold fixed fields, high key excluded.
pub(crate) const USABLE: usize = PAGE_SIZE - BODY;

/// Overflow-page fields.
const OVF_NEXT: usize = HEADER_LEN;
const OVF_LEN: usize = HEADER_LEN + 8;
const OVF_DATA: usize = HEADER_LEN + 12;
/// Value bytes one overflow page holds.
pub(crate) const OVERFLOW_CAP: usize = PAGE_SIZE - OVF_DATA;

fn u16_at(p: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([p[at], p[at + 1]])
}

fn put_u16(p: &mut [u8], at: usize, v: u16) {
    p[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn u64_at(p: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(p[at..at + 8].try_into().expect("8 bytes"))
}

fn put_u64(p: &mut [u8], at: usize, v: u64) {
    p[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

// ---------------------------------------------------------------------------
// Varints (LEB128, LevelDB `util/coding.cc`).

/// Appends `v` as a varint.
pub(crate) fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Bytes of `v` as a varint.
pub(crate) fn varint_len(v: u64) -> usize {
    (64 - (v | 1).leading_zeros() as usize).div_ceil(7)
}

/// Reads a varint at `*at`, advancing it. `None` if it runs past `end` or
/// exceeds 64 bits.
#[inline]
fn get_varint(p: &[u8], at: &mut usize, end: usize) -> Option<u64> {
    // PERF (rmp #670): one and two bytes, inline: the tag of every value of
    // 8 to 1 023 bytes takes two.
    if let Some(&[a, b, ..]) = p.get(*at..end) {
        if a < 0x80 {
            *at += 1;
            return Some(u64::from(a));
        }
        if b < 0x80 {
            *at += 2;
            return Some(u64::from(a & 0x7F) | u64::from(b) << 7);
        }
    }
    get_long_varint(p, at, end)
}

/// [`get_varint`] of any length.
fn get_long_varint(p: &[u8], at: &mut usize, end: usize) -> Option<u64> {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        if *at >= end || shift > 63 {
            return None;
        }
        let b = p[*at];
        *at += 1;
        // The tenth byte holds the highest bit alone: any other bit would
        // be lost (rmp #460).
        if shift == 63 && b > 1 {
            return None;
        }
        v |= u64::from(b & 0x7F) << shift;
        if b < 0x80 {
            return Some(v);
        }
        shift += 7;
    }
}

// ---------------------------------------------------------------------------
// Field-delta adjacency keys (TS-06; module documentation).

/// The fields of an adjacency key: node, direction, edge type, neighbour,
/// edge identifier. `None` for a key of another length.
fn adj_fields(k: &[u8]) -> Option<[u64; 5]> {
    if k.len() != ADJ_KEY_LEN {
        return None;
    }
    let be = |at: usize| u64::from_be_bytes(k[at..at + 8].try_into().expect("8 bytes"));
    Some([be(0), u64::from(k[8]), be(9), be(17), be(25)])
}

/// Writes the adjacency key of fields `f` into `k`, [`ADJ_KEY_LEN`] bytes.
fn put_adj(k: &mut [u8], f: [u64; 5]) {
    k[0..8].copy_from_slice(&f[0].to_be_bytes());
    k[8] = f[1] as u8;
    k[9..17].copy_from_slice(&f[2].to_be_bytes());
    k[17..25].copy_from_slice(&f[3].to_be_bytes());
    k[25..33].copy_from_slice(&f[4].to_be_bytes());
}

/// The field deltas of one entry: at most four varints of 10 bytes.
struct Delta {
    buf: [u8; 40],
    len: usize,
}

impl Delta {
    fn new() -> Delta {
        Delta {
            buf: [0; 40],
            len: 0,
        }
    }

    fn push(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.buf[self.len] = (v as u8) | 0x80;
            self.len += 1;
            v >>= 7;
        }
        self.buf[self.len] = v as u8;
        self.len += 1;
    }

    fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

/// Encodes adjacency key `key` as field deltas from `prev` into `d` and
/// returns its code (module documentation); `None` when either key has
/// another shape, `key` is not above `prev`, or a direction and edge type
/// that differ from those of `prev` do not fit one varint (a direction
/// above 1, or an edge type of 2⁶³ and more), which the code-0 form then
/// stores. A run of entries of one node and direction 2 (undirected edges)
/// so stores one whole key per edge type.
fn field_delta(prev: &[u8], key: &[u8], d: &mut Delta) -> Option<u64> {
    let (a, b) = (adj_fields(prev)?, adj_fields(key)?);
    let same_node = a[0] == b[0];
    let same_dt = a[1] == b[1] && a[2] == b[2];
    if key <= prev || (!same_dt && (b[1] > 1 || b[2] >= 1 << 63)) {
        return None;
    }
    d.len = 0;
    if !same_node {
        d.push(b[0] - a[0]);
    }
    if !same_dt {
        d.push(b[2] << 1 | b[1]);
    }
    if same_node && same_dt {
        d.push(b[3] - a[3]);
    } else {
        d.push(b[3]);
    }
    d.push(b[4]);
    Some(1 | u64::from(same_node) << 1 | u64::from(same_dt) << 2)
}

/// Decodes the fields of an entry with code `code` and field deltas
/// `bytes` after the key `prev`. `None` if malformed.
fn field_decode(prev: &[u8], code: usize, bytes: &[u8]) -> Option<[u64; 5]> {
    if code & 1 == 0 || code > 7 {
        return None;
    }
    let a = adj_fields(prev)?;
    let (mut at, end) = (0, bytes.len());
    let node = if code & 2 != 0 {
        a[0]
    } else {
        a[0].checked_add(get_varint(bytes, &mut at, end)?)?
    };
    let (dir, ty) = if code & 4 != 0 {
        (a[1], a[2])
    } else {
        let v = get_varint(bytes, &mut at, end)?;
        (v & 1, v >> 1)
    };
    let nbr = if code & 6 == 6 {
        a[3].checked_add(get_varint(bytes, &mut at, end)?)?
    } else {
        get_varint(bytes, &mut at, end)?
    };
    let eid = get_varint(bytes, &mut at, end)?;
    (at == end).then_some([node, dir, ty, nbr, eid])
}

/// Rebuilds in `key`, which holds the previous key (empty before a restart
/// point), the key of entry `e` of leaf `p`, which stores `keys`. `None` if
/// malformed.
fn rebuild(keys: Keys, key: &mut Vec<u8>, p: &[u8], e: &RawEntry) -> Option<()> {
    let stored = &p[e.key.clone()];
    match keys {
        Keys::Prefix => {
            if e.shared > key.len() {
                return None;
            }
            key.truncate(e.shared);
            key.extend_from_slice(stored);
        }
        Keys::Fields if e.shared == 0 => {
            key.clear();
            key.extend_from_slice(stored);
        }
        Keys::Fields => {
            let f = field_decode(key, e.shared, stored)?;
            key.resize(ADJ_KEY_LEN, 0);
            put_adj(key, f);
        }
    }
    Some(())
}

/// [`rebuild`] into `out` from the previous key `prev`.
fn rebuild_into(keys: Keys, prev: &[u8], p: &[u8], e: &RawEntry, out: &mut Vec<u8>) -> Option<()> {
    out.clear();
    match keys {
        Keys::Prefix => {
            out.extend_from_slice(prev.get(..e.shared)?);
            out.extend_from_slice(&p[e.key.clone()]);
            Some(())
        }
        Keys::Fields => {
            out.extend_from_slice(prev);
            rebuild(keys, out, p, e)
        }
    }
}

// ---------------------------------------------------------------------------
// Key comparison of the searches.

/// The first eight bytes of `k` as a big-endian number, a shorter key
/// padded with zeros. Where the heads of two keys differ, they order the
/// keys as their bytes do: the first difference is at a byte both have, or
/// at one that only the key with the greater head has.
fn head(k: &[u8]) -> u64 {
    if let Some(h) = k.first_chunk() {
        return u64::from_be_bytes(*h);
    }
    let mut b = [0; 8];
    b[..k.len()].copy_from_slice(k);
    u64::from_be_bytes(b)
}

/// A key searched for, with its [`head`].
///
/// PERF (rmp #670): a look-up compares its key with about 30 others. One
/// integer comparison decides nearly all of them, an element identifier
/// always, where each took a call of `memcmp`. PostgreSQL sorts with
/// abbreviated keys in the same way (R-PG @ `9d8a5ab`
/// `src/backend/utils/sort/tuplesort.c`, "abbreviated keys"), and SQLite
/// compares the row identifiers of a table B-tree as integers
/// (`sqlite3BtreeTableMoveto`).
#[derive(Clone, Copy)]
struct Probe<'k> {
    key: &'k [u8],
    head: u64,
}

impl<'k> Probe<'k> {
    fn new(key: &'k [u8]) -> Probe<'k> {
        Probe {
            key,
            head: head(key),
        }
    }

    /// Whether `other`, whose [`head`] is `h`, is at or below the key.
    #[inline]
    fn is_at_or_above(&self, other: &[u8], h: u64) -> bool {
        if h == self.head {
            other <= self.key
        } else {
            h < self.head
        }
    }
}

// ---------------------------------------------------------------------------
// Fields common to leaves and inner pages.

/// Whether the page is marked deleted (TS-05 Underflow).
pub(crate) fn is_deleted(p: &[u8]) -> bool {
    p[FLAGS] & DELETED != 0
}

/// How the leaf `p` stores its keys.
pub(crate) fn keys(p: &[u8]) -> Keys {
    if p[FLAGS] & FIELD_KEYS != 0 {
        Keys::Fields
    } else {
        Keys::Prefix
    }
}

fn set_keys(p: &mut [u8], keys: Keys) {
    match keys {
        Keys::Prefix => p[FLAGS] &= !FIELD_KEYS,
        Keys::Fields => p[FLAGS] |= FIELD_KEYS,
    }
}

/// Level: 0 for a leaf.
pub(crate) fn level(p: &[u8]) -> u8 {
    p[LEVEL]
}

/// Entries of a leaf, or keys of an inner page.
pub(crate) fn count(p: &[u8]) -> usize {
    usize::from(u16_at(p, COUNT))
}

/// The right sibling, or [`NONE`].
pub(crate) fn right(p: &[u8]) -> u64 {
    u64_at(p, RIGHT)
}

/// Sets the right sibling.
pub(crate) fn set_right(p: &mut [u8], r: u64) {
    put_u64(p, RIGHT, r);
}

/// Whether page `p`, which is not deleted, has a right sibling exactly when
/// it has a high key: only the right-most page of a level has neither.
pub(crate) fn links_agree(p: &[u8]) -> bool {
    (right(p) == NONE) == high_key(p).is_none()
}

/// The high key, or `None` for +∞. `None` also for a malformed length;
/// [`body_start`] reports that case.
pub(crate) fn high_key(p: &[u8]) -> Option<&[u8]> {
    let n = u16_at(p, HK_LEN);
    if n == NO_HIGH_KEY || usize::from(n) > MAX_KEY {
        return None;
    }
    Some(&p[BODY..BODY + usize::from(n)])
}

/// Offset where the body starts, after the high key, or `None` if the
/// stored length is malformed.
pub(crate) fn body_start(p: &[u8]) -> Option<usize> {
    let n = u16_at(p, HK_LEN);
    if n == NO_HIGH_KEY {
        Some(BODY)
    } else if usize::from(n) <= MAX_KEY {
        Some(BODY + usize::from(n))
    } else {
        None
    }
}

/// Whether `key` lies beyond the page's high key, so a reader must move
/// right (Lehman and Yao).
pub(crate) fn beyond_high_key(p: &[u8], key: &[u8]) -> bool {
    high_key(p).is_some_and(|hk| key >= hk)
}

/// Marks the page deleted and empties it, keeping its right link and high
/// key, so a reader that reaches it moves right (TS-05 Underflow).
pub(crate) fn mark_deleted(p: &mut [u8]) {
    p[FLAGS] |= DELETED;
    put_u16(p, COUNT, 0);
    put_u16(p, RESTARTS, 0);
    let start = body_start(p).unwrap_or(BODY);
    put_u16(p, DATA_END, start as u16);
}

/// Writes the fixed fields and high key of a tree page after `page::init`.
fn init_tree_page(
    p: &mut [u8],
    page_type: PageType,
    tree: u64,
    level: u8,
    hk: Option<&[u8]>,
    right: u64,
) -> usize {
    page::init(p, page_type, tree);
    p[LEVEL] = level;
    put_u64(p, RIGHT, right);
    match hk {
        None => {
            put_u16(p, HK_LEN, NO_HIGH_KEY);
            BODY
        }
        Some(k) => {
            debug_assert!(k.len() <= MAX_KEY);
            put_u16(p, HK_LEN, k.len() as u16);
            p[BODY..BODY + k.len()].copy_from_slice(k);
            BODY + k.len()
        }
    }
}

/// Writes an empty root leaf of `tree`, whose keys are stored as `keys`:
/// no high key, no sibling.
pub(crate) fn init_empty_leaf(p: &mut [u8], tree: u64, keys: Keys) {
    let start = init_tree_page(p, PageType::Leaf, tree, 0, None, NONE);
    set_keys(p, keys);
    put_u16(p, DATA_END, start as u16);
}

// ---------------------------------------------------------------------------
// Values.

/// A value as stored in a leaf entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Value<'a> {
    /// Bytes stored in the entry.
    Inline(&'a [u8]),
    /// A value of `len` bytes in the overflow chain starting at `first`.
    Overflow {
        /// Value length in bytes.
        len: u64,
        /// First overflow page.
        first: u64,
    },
}

impl Value<'_> {
    /// Bytes the value takes in an entry: the tag and the inline bytes or
    /// the page number. The stamp bits never change the tag's length.
    fn encoded_len(&self) -> usize {
        match *self {
            Value::Inline(v) => varint_len((v.len() as u64) << TAG_SHIFT) + v.len(),
            Value::Overflow { len, .. } => varint_len((len << TAG_SHIFT) | TAG_OVERFLOW) + 8,
        }
    }
}

/// Tag bit of a value in an overflow chain.
const TAG_OVERFLOW: u64 = 1;
/// Tag bit of a present `created_ts`.
const TAG_CREATED: u64 = 2;
/// Tag bit of a present `deleted_ts`.
const TAG_DELETED: u64 = 4;
/// Tag bit of a version entry (TS-06 Version entries, format version 2).
pub(crate) const TAG_VERSION: u64 = 8;
/// The tag's shift of the value length, past the four bits above.
pub(crate) const TAG_SHIFT: u32 = 4;

/// The MVCC stamps of a leaf entry (TS-06 Stamps, TS-14): commit
/// timestamps, 0 when absent. Commit timestamps start at 1, so 0 is never
/// one. An absent `created` means the entry is visible to every snapshot
/// ("frozen", or an unstamped tree); an absent `deleted` means it is live.
/// `version` marks a version entry (tag bit 3): an old version of the entry
/// whose key is this key less its last 8 bytes (TS-06 Version entries).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Stamps {
    /// `created_ts`; in the node and edge trees, the record's `version_ts`.
    pub(crate) created: u64,
    /// `deleted_ts`.
    pub(crate) deleted: u64,
    /// A version entry.
    pub(crate) version: bool,
}

impl Stamps {
    /// No stamp: an unstamped entry, or a frozen live one.
    pub(crate) const NONE: Stamps = Stamps {
        created: 0,
        deleted: 0,
        version: false,
    };

    /// Stamps of an entry that is not a version entry.
    pub(crate) const fn new(created: u64, deleted: u64) -> Stamps {
        Stamps {
            created,
            deleted,
            version: false,
        }
    }

    /// Whether the entry is visible to snapshot `s`: created at or below
    /// it, and not deleted at or below it (TS-14; PostgreSQL's `xmin`/`xmax`
    /// test, R-PG `src/backend/access/heap/heapam_visibility.c:939`).
    pub(crate) fn visible_at(self, s: u64) -> bool {
        self.created <= s && (self.deleted == 0 || self.deleted > s)
    }

    /// The tag bits of the present stamps and of a version entry.
    fn bits(self) -> u64 {
        (if self.created != 0 { TAG_CREATED } else { 0 })
            | (if self.deleted != 0 { TAG_DELETED } else { 0 })
            | (if self.version { TAG_VERSION } else { 0 })
    }

    /// Bytes of the present stamps.
    fn encoded_len(self) -> usize {
        (if self.created != 0 {
            varint_len(self.created)
        } else {
            0
        }) + (if self.deleted != 0 {
            varint_len(self.deleted)
        } else {
            0
        })
    }

    /// These stamps with `created` dropped if it is at or below `horizon`:
    /// the entry is then visible to every snapshot (TS-06 frozen, TS-14).
    pub(crate) fn frozen(self, horizon: u64) -> Stamps {
        if self.created != 0 && self.created <= horizon {
            Stamps { created: 0, ..self }
        } else {
            self
        }
    }
}

// ---------------------------------------------------------------------------
// Leaf reading.

/// Header of a leaf, read once per operation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LeafView {
    start: usize,
    end: usize,
    count: usize,
    restarts: usize,
}

/// Validates the layout fields of a leaf.
pub(crate) fn leaf_view(p: &[u8]) -> Option<LeafView> {
    let start = body_start(p)?;
    let count = count(p);
    let restarts = usize::from(u16_at(p, RESTARTS));
    let end = usize::from(u16_at(p, DATA_END));
    if restarts != count.div_ceil(RESTART_INTERVAL) || end < start || end + 2 * restarts > PAGE_SIZE
    {
        return None;
    }
    Some(LeafView {
        start,
        end,
        count,
        restarts,
    })
}

impl LeafView {
    /// Entries in the leaf.
    pub(crate) fn count(&self) -> usize {
        self.count
    }

    fn restart(&self, p: &[u8], i: usize) -> Option<usize> {
        let at = usize::from(u16_at(p, PAGE_SIZE - 2 * (i + 1)));
        (at >= self.start && at < self.end).then_some(at)
    }

    /// Bytes used by the leaf body: entries and restart array.
    pub(crate) fn used_bytes(&self) -> usize {
        self.end - self.start + 2 * self.restarts
    }
}

/// One decoded entry header.
struct RawEntry {
    shared: usize,
    key: Range<usize>,
    value: RawValue,
    stamps: Stamps,
    next: usize,
}

#[derive(Clone, Copy)]
enum RawValue {
    Inline(usize, usize),
    Overflow { len: u64, first: u64 },
}

/// Decodes the entry at `at`, with the limit `end`.
///
/// PERF (rmp #670): inline, so that a search that passes over an entry
/// keeps its lengths in registers and builds no [`RawEntry`] in memory.
#[inline(always)]
fn raw_entry(p: &[u8], at: usize, end: usize) -> Option<RawEntry> {
    let mut o = at;
    // LevelDB's fast path: the lengths of the key in one byte each.
    let (shared, unshared) = if o + 2 <= end && (p[o] | p[o + 1]) < 0x80 {
        o += 2;
        (usize::from(p[o - 2]), usize::from(p[o - 1]))
    } else {
        let s = get_varint(p, &mut o, end)?;
        let u = get_varint(p, &mut o, end)?;
        (usize::try_from(s).ok()?, usize::try_from(u).ok()?)
    };
    let tag = get_varint(p, &mut o, end)?;
    let mut stamps = Stamps {
        version: tag & TAG_VERSION != 0,
        ..Stamps::NONE
    };
    if tag & TAG_CREATED != 0 {
        stamps.created = get_varint(p, &mut o, end).filter(|&t| t != 0)?;
    }
    if tag & TAG_DELETED != 0 {
        stamps.deleted = get_varint(p, &mut o, end).filter(|&t| t != 0)?;
    }
    // `checked_add`: a checksum-valid but malformed leaf can hold any
    // varint here, and an overflow must decode as malformed, not panic.
    if shared.checked_add(unshared)? > MAX_KEY || unshared > end - o {
        return None;
    }
    let key = o..o + unshared;
    o += unshared;
    let value = if tag & TAG_OVERFLOW == 0 {
        let len = usize::try_from(tag >> TAG_SHIFT).ok()?;
        if len > MAX_INLINE || len > end - o {
            return None;
        }
        o += len;
        RawValue::Inline(o - len, len)
    } else {
        if end - o < 8 {
            return None;
        }
        let first = u64_at(p, o);
        o += 8;
        RawValue::Overflow {
            len: tag >> TAG_SHIFT,
            first,
        }
    };
    Some(RawEntry {
        shared,
        key,
        value,
        stamps,
        next: o,
    })
}

fn value_of(p: &[u8], v: RawValue) -> Value<'_> {
    match v {
        RawValue::Inline(at, len) => Value::Inline(&p[at..at + len]),
        RawValue::Overflow { len, first } => Value::Overflow { len, first },
    }
}

/// Index of the restart group that may hold `key`: the last restart point
/// whose key is at most `key`, or 0. Binary search over the restart array
/// comparing the full keys of restart entries in place, as LevelDB's
/// `Block::Iter::Seek` (R-LEVELDB `table/block.cc:164-210`).
fn find_group(p: &[u8], v: &LeafView, key: &[u8]) -> Option<usize> {
    let probe = Probe::new(key);
    let (mut lo, mut hi) = (0, v.restarts);
    // Invariant: groups < lo start at or below `key`; groups >= hi above it.
    while lo < hi {
        let mid = (lo + hi) / 2;
        let at = v.restart(p, mid)?;
        let e = raw_entry(p, at, v.end)?;
        if e.shared != 0 {
            return None;
        }
        let k = &p[e.key];
        if probe.is_at_or_above(k, head(k)) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Some(lo.saturating_sub(1))
}

/// The steps of [`look`].
pub(crate) const LOOKS: usize = 5;

/// Reads what step `step` of a search of leaf `p` reads, whatever its key:
/// the header; the restart array; the middle restart entry; the two that the
/// next step chooses from; the four after them. The bytes read, added up, mean
/// nothing. Any page is accepted.
pub(crate) fn look(p: &[u8], step: usize) -> usize {
    let restarts = usize::from(u16_at(p, RESTARTS)).min(PAGE_SIZE / 2);
    if step == 0 || restarts == 0 {
        return restarts;
    }
    let entry = |eighths: usize| {
        let i = eighths * restarts / 8;
        usize::from(u16_at(p, PAGE_SIZE - 2 * (i + 1)))
    };
    let byte = |eighths: usize| p.get(entry(eighths)).map_or(0, |&b| usize::from(b));
    match step {
        1 => entry(4),
        2 => byte(4),
        3 => byte(2) + byte(6),
        _ => byte(1) + byte(3) + byte(5) + byte(7),
    }
}

/// Result of a leaf search.
pub(crate) enum Found<'a> {
    /// The key is present with this value and these stamps.
    Hit(Value<'a>, Stamps),
    /// The key is absent.
    Miss,
}

/// Looks `key` up in a leaf. `buf` is scratch for key reconstruction.
pub(crate) fn leaf_get<'a>(p: &'a [u8], key: &[u8], buf: &mut Vec<u8>) -> Option<Found<'a>> {
    let v = leaf_view(p)?;
    if v.count == 0 {
        return Some(Found::Miss);
    }
    let g = find_group(p, &v, key)?;
    let mut at = v.restart(p, g)?;
    let mode = keys(p);
    let last = (g + 1) * RESTART_INTERVAL;
    let entries = last.min(v.count) - g * RESTART_INTERVAL;
    if mode == Keys::Prefix {
        return find_prefixed(p, at, v.end, entries, key);
    }
    buf.clear();
    for _ in 0..entries {
        let e = raw_entry(p, at, v.end)?;
        rebuild(mode, buf, p, &e)?;
        match buf.as_slice().cmp(key) {
            Ordering::Less => at = e.next,
            Ordering::Equal => return Some(Found::Hit(value_of(p, e.value), e.stamps)),
            Ordering::Greater => return Some(Found::Miss),
        }
    }
    Some(Found::Miss)
}

/// Looks `key` up among the `entries` entries of a leaf of
/// [`Keys::Prefix`] from the restart point at `at`, without rebuilding a
/// key.
///
/// `matched` is the length of the prefix that `key` shares with the entry
/// before, which is below `key`. An entry that shares more than that with
/// the entry before differs from `key` at the same byte, so it is below
/// `key` too, and its own bytes are not read. Any other entry has the first
/// `shared` bytes of `key`, so its stored bytes alone decide. SQLite's FTS5
/// searches its prefix-compressed leaves so (`fts5LeafSeek`, `nKeep` and
/// `nMatch`, `ext/fts5/fts5_index.c`, public domain, studied in libSQL @
/// `ebdb7b6`); unlike it, this search does not rely on `shared` being the
/// longest common prefix.
///
/// PERF (rmp #670): rebuilding each key and comparing it whole was 30 % of
/// the instructions of a node record read.
fn find_prefixed<'a>(
    p: &'a [u8],
    mut at: usize,
    end: usize,
    entries: usize,
    key: &[u8],
) -> Option<Found<'a>> {
    // A length known to the compiler: most bounds checks below go.
    let p: &[u8; PAGE_SIZE] = p.try_into().ok()?;
    let (mut before, mut matched) = (0, 0);
    for _ in 0..entries {
        let e = raw_entry(p, at, end)?;
        // As in `rebuild`: malformed.
        if e.shared > before {
            return None;
        }
        before = e.shared + e.key.len();
        at = e.next;
        if e.shared > matched {
            continue;
        }
        let (stored, rest) = (&p[e.key], &key[e.shared..]);
        let n = common_prefix(stored, rest);
        match (stored.get(n), rest.get(n)) {
            (None, None) => return Some(Found::Hit(value_of(p, e.value), e.stamps)),
            (Some(a), Some(b)) if a > b => return Some(Found::Miss),
            // `key` is a proper prefix of the entry's key.
            (Some(_), None) => return Some(Found::Miss),
            _ => matched = e.shared + n,
        }
    }
    Some(Found::Miss)
}

/// Calls `f` with each entry of the leaf whose key is at least `from`, in
/// order, with its value and stamps, until `f` returns `false`. Returns
/// `None` on a malformed leaf.
pub(crate) fn leaf_for_each_from<'a>(
    p: &'a [u8],
    from: &[u8],
    buf: &mut Vec<u8>,
    mut f: impl FnMut(&[u8], Value<'a>, Stamps) -> bool,
) -> Option<()> {
    let v = leaf_view(p)?;
    if v.count == 0 {
        return Some(());
    }
    let g = find_group(p, &v, from)?;
    let mut at = v.restart(p, g)?;
    let mode = keys(p);
    buf.clear();
    for _ in g * RESTART_INTERVAL..v.count {
        let e = raw_entry(p, at, v.end)?;
        rebuild(mode, buf, p, &e)?;
        at = e.next;
        if buf.as_slice() >= from && !f(buf, value_of(p, e.value), e.stamps) {
            return Some(());
        }
    }
    Some(())
}

// ---------------------------------------------------------------------------
// Decoded entries, for rewriting leaves.

/// Decoded leaf entries: keys and inline values in one arena, so decoding
/// allocates nothing once the buffers have grown.
#[derive(Debug, Default)]
pub(crate) struct Entries {
    bytes: Vec<u8>,
    items: Vec<Item>,
    /// Scratch for key reconstruction while decoding.
    key: Vec<u8>,
    /// How the leaf these entries are written to stores its keys: the
    /// decoded leaf's, else [`Keys::Prefix`].
    keys: Keys,
}

#[derive(Debug, Clone)]
struct Item {
    key: Range<u32>,
    value: ItemValue,
    stamps: Stamps,
    /// Length of the prefix shared with the previous entry, when known
    /// from decoding ([`UNKNOWN`] otherwise), so re-encoding an unchanged
    /// neighbour needs no comparison.
    shared: u16,
}

/// [`Item::shared`] value of an entry whose shared prefix is not known.
const UNKNOWN: u16 = u16::MAX;

#[derive(Debug, Clone)]
enum ItemValue {
    Inline(Range<u32>),
    Overflow { len: u64, first: u64 },
}

impl Entries {
    pub(crate) fn clear(&mut self) {
        self.bytes.clear();
        self.items.clear();
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    fn store(&mut self, b: &[u8]) -> Range<u32> {
        let at = self.bytes.len() as u32;
        self.bytes.extend_from_slice(b);
        at..self.bytes.len() as u32
    }

    fn item(&mut self, key: &[u8], value: Value<'_>, stamps: Stamps) -> Item {
        let key = self.store(key);
        let value = match value {
            Value::Inline(v) => ItemValue::Inline(self.store(v)),
            Value::Overflow { len, first } => ItemValue::Overflow { len, first },
        };
        Item {
            key,
            value,
            stamps,
            shared: UNKNOWN,
        }
    }

    /// Appends an unstamped entry.
    pub(crate) fn push(&mut self, key: &[u8], value: Value<'_>) {
        self.push_stamped(key, value, Stamps::NONE);
    }

    /// Appends an entry with `stamps`.
    pub(crate) fn push_stamped(&mut self, key: &[u8], value: Value<'_>, stamps: Stamps) {
        let it = self.item(key, value, stamps);
        self.items.push(it);
    }

    /// Appends an entry that shares `shared` bytes with the previous one.
    fn push_shared(&mut self, key: &[u8], value: Value<'_>, stamps: Stamps, shared: usize) {
        let mut it = self.item(key, value, stamps);
        it.shared = shared as u16;
        self.items.push(it);
    }

    /// Inserts an entry at position `i`.
    pub(crate) fn insert(&mut self, i: usize, key: &[u8], value: Value<'_>, stamps: Stamps) {
        let it = self.item(key, value, stamps);
        self.items.insert(i, it);
        self.forget_shared(i + 1);
    }

    /// Entry `i` follows a different entry now.
    fn forget_shared(&mut self, i: usize) {
        if let Some(it) = self.items.get_mut(i) {
            it.shared = UNKNOWN;
        }
    }

    /// Length of the prefix entry `i` shares with entry `i - 1`.
    fn shared(&self, i: usize) -> usize {
        match self.items[i].shared {
            UNKNOWN => common_prefix(self.key(i - 1), self.key(i)),
            n => usize::from(n),
        }
    }

    /// Replaces the value and stamps of entry `i`.
    pub(crate) fn set_value(&mut self, i: usize, value: Value<'_>, stamps: Stamps) {
        let it = self.item(&[], value, stamps);
        self.items[i].value = it.value;
        self.items[i].stamps = stamps;
    }

    /// Stamps of entry `i`.
    pub(crate) fn stamps(&self, i: usize) -> Stamps {
        self.items[i].stamps
    }

    /// Replaces the stamps of entry `i`.
    pub(crate) fn set_stamps(&mut self, i: usize, stamps: Stamps) {
        self.items[i].stamps = stamps;
    }

    /// Removes entry `i`.
    pub(crate) fn remove(&mut self, i: usize) {
        self.items.remove(i);
        self.forget_shared(i);
    }

    /// Key of entry `i`.
    pub(crate) fn key(&self, i: usize) -> &[u8] {
        let r = &self.items[i].key;
        &self.bytes[r.start as usize..r.end as usize]
    }

    /// Value of entry `i`.
    pub(crate) fn value(&self, i: usize) -> Value<'_> {
        match &self.items[i].value {
            ItemValue::Inline(r) => Value::Inline(&self.bytes[r.start as usize..r.end as usize]),
            ItemValue::Overflow { len, first } => Value::Overflow {
                len: *len,
                first: *first,
            },
        }
    }

    /// First position whose key is not below `key`, and whether it equals
    /// `key`.
    pub(crate) fn search(&self, key: &[u8]) -> (usize, bool) {
        let i = self
            .items
            .partition_point(|it| &self.bytes[it.key.start as usize..it.key.end as usize] < key);
        (i, i < self.items.len() && self.key(i) == key)
    }

    /// Sets how the leaf these entries are written to stores its keys.
    pub(crate) fn set_keys(&mut self, keys: Keys) {
        self.keys = keys;
    }

    /// Bytes entry `i` takes when encoded after entry `i - 1`, as a
    /// restart point if `restart`.
    pub(crate) fn encoded_len(&self, i: usize, restart: bool) -> usize {
        let key = self.key(i);
        let mut d = Delta::new();
        let (slot, stored) = match (self.keys, restart) {
            (_, true) => (0, key.len()),
            (Keys::Prefix, false) => {
                let shared = self.shared(i);
                (shared as u64, key.len() - shared)
            }
            (Keys::Fields, false) => match field_delta(self.key(i - 1), key, &mut d) {
                Some(code) => (code, d.len),
                None => (0, key.len()),
            },
        };
        varint_len(slot)
            + varint_len(stored as u64)
            + stored
            + self.value(i).encoded_len()
            + self.stamps(i).encoded_len()
    }

    /// Encoded body bytes (entries and restart array) of entries
    /// `range` laid out as one leaf whose first entry is a restart point.
    pub(crate) fn body_len(&self, range: Range<usize>) -> usize {
        let n = range.len();
        let mut bytes = 2 * n.div_ceil(RESTART_INTERVAL);
        for (k, i) in range.enumerate() {
            bytes += self.encoded_len(i, k % RESTART_INTERVAL == 0);
        }
        bytes
    }
}

/// Length of the common prefix of `a` and `b`.
///
/// Compares eight bytes at a time; the first differing byte of a
/// mismatching word is found from the XOR's trailing zeros (bytes are
/// loaded little-endian). Measured: the byte-wise iterator took 36 % of
/// `put` time (raw/t14-perf-put-before.folded).
pub(crate) fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    while i + 8 <= n {
        let x = u64::from_le_bytes(a[i..i + 8].try_into().expect("8 bytes"));
        let y = u64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"));
        if x != y {
            return i + ((x ^ y).trailing_zeros() / 8) as usize;
        }
        i += 8;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

/// Decodes entries `first_group * 16 ..` of a leaf into `out`, which is
/// cleared first.
pub(crate) fn leaf_decode(p: &[u8], first_group: usize, out: &mut Entries) -> Option<()> {
    leaf_decode_frozen(p, first_group, out, 0)
}

/// [`leaf_decode`], dropping every `created_ts` at or below `horizon`
/// ([`Stamps::frozen`]); 0 drops none.
fn leaf_decode_frozen(p: &[u8], first_group: usize, out: &mut Entries, horizon: u64) -> Option<()> {
    out.clear();
    let mode = keys(p);
    out.keys = mode;
    let v = leaf_view(p)?;
    if v.count == 0 {
        return Some(());
    }
    let mut at = v.restart(p, first_group)?;
    let mut key = std::mem::take(&mut out.key);
    key.clear();
    let mut ok = true;
    for _ in first_group * RESTART_INTERVAL..v.count {
        let Some(e) = raw_entry(p, at, v.end) else {
            ok = false;
            break;
        };
        if rebuild(mode, &mut key, p, &e).is_none() {
            ok = false;
            break;
        }
        // A restart point stores no shared length, and a field-delta entry
        // none at all: it stays unknown.
        let stamps = e.stamps.frozen(horizon);
        if out.len().is_multiple_of(RESTART_INTERVAL) || mode == Keys::Fields {
            out.push_stamped(&key, value_of(p, e.value), stamps);
        } else {
            out.push_shared(&key, value_of(p, e.value), stamps, e.shared);
        }
        at = e.next;
    }
    out.key = key;
    (ok && at == v.end).then_some(())
}

/// Scratch buffers for encoding a leaf.
#[derive(Debug, Default)]
pub(crate) struct Encoder {
    bytes: Vec<u8>,
    offsets: Vec<u16>,
    /// Keys reconstructed by [`leaf_apply`]: the current entry's, the next
    /// one's, and the key a re-encoded entry is delta-encoded against.
    cur: Vec<u8>,
    next: Vec<u8>,
    prev: Vec<u8>,
}

/// Appends an entry whose `shared` slot is `slot` and whose stored key
/// bytes are `stored`, with value `value` and `stamps`.
fn encode_parts(out: &mut Vec<u8>, slot: u64, stored: &[u8], value: Value<'_>, stamps: Stamps) {
    put_varint(out, slot);
    put_varint(out, stored.len() as u64);
    let tag = match value {
        Value::Inline(v) => (v.len() as u64) << TAG_SHIFT,
        Value::Overflow { len, .. } => (len << TAG_SHIFT) | TAG_OVERFLOW,
    };
    put_varint(out, tag | stamps.bits());
    if stamps.created != 0 {
        put_varint(out, stamps.created);
    }
    if stamps.deleted != 0 {
        put_varint(out, stamps.deleted);
    }
    out.extend_from_slice(stored);
    match value {
        Value::Inline(v) => out.extend_from_slice(v),
        Value::Overflow { first, .. } => out.extend_from_slice(&first.to_le_bytes()),
    }
}

/// Appends an entry with key `key` after the key `prev` (`None` for a
/// restart point) of a leaf that stores `keys`. `known` is the length of
/// the prefix `key` shares with `prev`, when the caller knows it
/// ([`Keys::Prefix`] only).
fn encode_key_entry(
    out: &mut Vec<u8>,
    keys: Keys,
    prev: Option<&[u8]>,
    key: &[u8],
    known: Option<usize>,
    value: Value<'_>,
    stamps: Stamps,
) {
    let mut d = Delta::new();
    let (slot, stored): (u64, &[u8]) = match (keys, prev) {
        (_, None) => (0, key),
        (Keys::Prefix, Some(prev)) => {
            let shared = known.unwrap_or_else(|| common_prefix(prev, key));
            (shared as u64, &key[shared..])
        }
        (Keys::Fields, Some(prev)) => match field_delta(prev, key, &mut d) {
            Some(code) => (code, d.bytes()),
            None => (0, key),
        },
    };
    encode_parts(out, slot, stored, value, stamps);
}

/// Appends entry `i` of `es` to `out`.
fn encode_entry(out: &mut Vec<u8>, es: &Entries, i: usize, restart: bool) {
    let prev = (!restart).then(|| es.key(i - 1));
    let known = (!restart && es.keys == Keys::Prefix).then(|| es.shared(i));
    encode_key_entry(
        out,
        es.keys,
        prev,
        es.key(i),
        known,
        es.value(i),
        es.stamps(i),
    );
}

/// Writes `bytes` as the leaf's entry stream from offset `base` to its end,
/// and `offsets` as restart points `first_restart..`, for a leaf of `count`
/// entries. Returns `false`, leaving the page unchanged, if they do not fit.
fn commit_tail(
    p: &mut [u8],
    base: usize,
    first_restart: usize,
    bytes: &[u8],
    offsets: &[u16],
    count: usize,
) -> bool {
    let restarts = count.div_ceil(RESTART_INTERVAL);
    debug_assert_eq!(first_restart + offsets.len(), restarts);
    let end = base + bytes.len();
    if end + 2 * restarts > PAGE_SIZE {
        return false;
    }
    p[base..end].copy_from_slice(bytes);
    for (k, off) in offsets.iter().enumerate() {
        put_u16(p, PAGE_SIZE - 2 * (first_restart + k + 1), *off);
    }
    // Zero the free gap, so stale bytes never reach disk.
    p[end..PAGE_SIZE - 2 * restarts].fill(0);
    put_u16(p, COUNT, count as u16);
    put_u16(p, RESTARTS, restarts as u16);
    put_u16(p, DATA_END, end as u16);
    true
}

/// Writes entries `range` of `es` as the leaf entries starting with restart
/// group `first_group`, keeping groups before it. `enc` is scratch. Returns
/// `false`, leaving the page unchanged, if they do not fit.
fn write_entries(
    p: &mut [u8],
    first_group: usize,
    es: &Entries,
    range: Range<usize>,
    enc: &mut Encoder,
) -> bool {
    let start = body_start(p).expect("valid high key");
    let base = if first_group == 0 {
        start
    } else {
        usize::from(u16_at(p, PAGE_SIZE - 2 * (first_group + 1)))
    };
    let Encoder { bytes, offsets, .. } = enc;
    bytes.clear();
    offsets.clear();
    for (k, i) in range.clone().enumerate() {
        let restart = k % RESTART_INTERVAL == 0;
        if restart {
            offsets.push((base + bytes.len()) as u16);
        }
        encode_entry(bytes, es, i, restart);
    }
    let count = first_group * RESTART_INTERVAL + range.len();
    commit_tail(p, base, first_group, bytes, offsets, count)
}

/// Where a tree page sits: its tree, level, high key and right sibling.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place<'a> {
    /// Tree identifier.
    pub(crate) tree: u64,
    /// Level: 0 for a leaf.
    pub(crate) level: u8,
    /// High key, `None` for +∞.
    pub(crate) high_key: Option<&'a [u8]>,
    /// Right sibling, or [`NONE`].
    pub(crate) right: u64,
}

/// Writes a whole leaf from `es[range]`. Returns `false` if it does not fit.
pub(crate) fn write_leaf(
    p: &mut [u8],
    at: Place<'_>,
    es: &Entries,
    range: Range<usize>,
    enc: &mut Encoder,
) -> bool {
    debug_assert_eq!(at.level, 0);
    init_tree_page(p, PageType::Leaf, at.tree, 0, at.high_key, at.right);
    set_keys(p, es.keys);
    write_entries(p, 0, es, range, enc)
}

/// A change to one key of a leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change<'a> {
    /// Insert or replace the value, with these stamps.
    Put(Value<'a>, Stamps),
    /// Remove the key.
    Delete,
    /// Set the delete stamp of the key to this commit timestamp, keeping
    /// its value and `created_ts` (TS-14 immutable entries, mutable records:
    /// a delete is a stamp).
    Restamp(u64),
}

/// Outcome of [`leaf_apply`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Applied {
    /// The leaf was changed. Holds the replaced or removed value's overflow
    /// chain, if any, which the caller frees.
    Done(Option<Chain>),
    /// A delete found no such key; the leaf is unchanged.
    NotFound,
    /// The change does not fit; the leaf is unchanged.
    Full,
}

/// The overflow chain of a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Chain {
    /// Its first page.
    pub(crate) first: u64,
    /// The length of the value in bytes.
    pub(crate) len: u64,
}

impl Chain {
    /// The pages of the chain: every page but the last is full.
    pub(crate) fn pages(self) -> u64 {
        self.len.div_ceil(OVERFLOW_CAP as u64)
    }
}

/// The overflow chain a value holds, if any.
pub(crate) fn chain_of(v: Value<'_>) -> Option<Chain> {
    match v {
        Value::Overflow { len, first } => Some(Chain { first, len }),
        Value::Inline(_) => None,
    }
}

/// Applies `change` for `key` to a leaf in place.
///
/// An insert or delete shifts every later entry by one position, so every
/// later restart point moves by one entry (TS-06 keeps every 16th entry a
/// restart point). Only the entries whose encoding changes are re-encoded:
/// the changed entry, the entry after it (its predecessor changed), and at
/// each later group boundary the entry that becomes a restart point (it now
/// stores its whole key) and the one that stops being one (it now stores a
/// delta). Every other entry keeps its predecessor and its restart status,
/// so its bytes stay valid and are copied in runs. The page bytes equal
/// those of decoding and re-encoding the tail (test
/// `apply_matches_the_full_reencode`).
///
/// PERF: the full decode and re-encode took 85 % of `put`
/// (raw/t14-perf-put.folded); see the report, `## #14`, "Put optimisation".
pub(crate) fn leaf_apply(
    p: &mut [u8],
    key: &[u8],
    change: Change<'_>,
    enc: &mut Encoder,
) -> Option<Applied> {
    let v = leaf_view(p)?;
    let mode = keys(p);
    let (g, base) = if v.count == 0 {
        (0, v.start)
    } else {
        let g = find_group(p, &v, key)?;
        (g, v.restart(p, g)?)
    };
    let Encoder {
        bytes,
        offsets,
        cur,
        next,
        prev,
    } = enc;
    bytes.clear();
    offsets.clear();
    cur.clear();
    // Position `i` of `key`: the first entry of group `g` on not below it.
    // `cur` ends as the key of entry `i - 1` (empty if `i` starts group
    // `g`), `next` as the key of entry `i`.
    let (mut k, mut at) = (g * RESTART_INTERVAL, base);
    let mut found = None;
    while k < v.count {
        let e = raw_entry(p, at, v.end)?;
        rebuild_into(mode, cur, p, &e, next)?;
        if next.as_slice() >= key {
            found = Some(e);
            break;
        }
        std::mem::swap(cur, next);
        at = e.next;
        k += 1;
    }
    let (i, at_i) = (k, at);
    let exists = found.is_some() && next.as_slice() == key;
    let restart = |j: usize| j.is_multiple_of(RESTART_INTERVAL);
    // Old entry `k` from `k` on becomes entry `k + 1` (insert), `k - 1`
    // (delete) or stays `k`. `run` starts the old bytes not yet copied;
    // `pred_changed`: the next walked entry follows a different entry now,
    // whose key `prev` holds.
    let (up, down);
    let mut run;
    let mut pred_changed;
    let freed = match (change, found) {
        (Change::Put(value, stamps), Some(e)) if exists => {
            if restart(i) {
                offsets.push(at_i as u16);
            }
            let pred = (!restart(i)).then_some(cur.as_slice());
            encode_key_entry(bytes, mode, pred, next, Some(e.shared), value, stamps);
            std::mem::swap(cur, next);
            (up, down, pred_changed) = (false, false, false);
            (k, at, run) = (i + 1, e.next, e.next);
            chain_of(value_of(p, e.value))
        }
        (Change::Restamp(deleted), Some(e)) if exists => {
            if restart(i) {
                offsets.push(at_i as u16);
            }
            let stamps = Stamps {
                deleted,
                ..e.stamps
            };
            let pred = (!restart(i)).then_some(cur.as_slice());
            encode_key_entry(
                bytes,
                mode,
                pred,
                next,
                Some(e.shared),
                value_of(p, e.value),
                stamps,
            );
            std::mem::swap(cur, next);
            (up, down, pred_changed) = (false, false, false);
            (k, at, run) = (i + 1, e.next, e.next);
            None
        }
        (Change::Put(value, stamps), _) => {
            if restart(i) {
                offsets.push(at_i as u16);
            }
            let pred = (!restart(i)).then_some(cur.as_slice());
            encode_key_entry(bytes, mode, pred, key, None, value, stamps);
            prev.clear();
            prev.extend_from_slice(key);
            (up, down, pred_changed) = (true, false, true);
            run = at_i;
            None
        }
        (Change::Delete, Some(e)) if exists => {
            prev.clear();
            prev.extend_from_slice(cur);
            std::mem::swap(cur, next);
            (up, down, pred_changed) = (false, true, true);
            (k, at, run) = (i + 1, e.next, e.next);
            chain_of(value_of(p, e.value))
        }
        (Change::Delete | Change::Restamp(_), _) => return Some(Applied::NotFound),
    };
    // `cur` holds the key of old entry `k - 1`.
    while k < v.count {
        let e = raw_entry(p, at, v.end)?;
        let nk = if up {
            k + 1
        } else if down {
            k - 1
        } else {
            k
        };
        if restart(nk) {
            offsets.push((at_i + bytes.len() + (at - run)) as u16);
        }
        if restart(nk) == restart(k) && (restart(nk) || !pred_changed) {
            // Same predecessor (or none) and restart status: same bytes.
            rebuild(mode, cur, p, &e)?;
        } else {
            bytes.extend_from_slice(&p[run..at]);
            if !restart(nk) && !pred_changed {
                prev.clear();
                prev.extend_from_slice(cur);
            }
            rebuild(mode, cur, p, &e)?;
            let pred = (!restart(nk)).then_some(prev.as_slice());
            encode_key_entry(bytes, mode, pred, cur, None, value_of(p, e.value), e.stamps);
            run = e.next;
        }
        pred_changed = false;
        at = e.next;
        k += 1;
    }
    if at != v.end {
        return None;
    }
    bytes.extend_from_slice(&p[run..v.end]);
    let count = if up {
        v.count + 1
    } else if down {
        v.count - 1
    } else {
        v.count
    };
    let first_restart = i.div_ceil(RESTART_INTERVAL);
    Some(
        if commit_tail(p, at_i, first_restart, bytes, offsets, count) {
            Applied::Done(freed)
        } else {
            Applied::Full
        },
    )
}

/// [`leaf_apply`] by decoding and re-encoding the tail of the leaf from the
/// key's restart group: the reference its bytes are tested against.
#[cfg(test)]
fn leaf_apply_reencode(
    p: &mut [u8],
    key: &[u8],
    change: Change<'_>,
    es: &mut Entries,
    enc: &mut Encoder,
) -> Option<Applied> {
    let v = leaf_view(p)?;
    let g = if v.count == 0 {
        0
    } else {
        find_group(p, &v, key)?
    };
    leaf_decode(p, g, es)?;
    let Edit::Done(freed) = edit_entries(es, key, change) else {
        return Some(Applied::NotFound);
    };
    let n = es.len();
    Some(if write_entries(p, g, es, 0..n, enc) {
        Applied::Done(freed)
    } else {
        Applied::Full
    })
}

/// Outcome of a change applied to decoded entries.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Edit {
    /// Applied; holds the replaced or removed value's overflow chain.
    Done(Option<Chain>),
    /// A delete or a delete stamp found no such key.
    NotFound,
}

/// Applies `change` for `key` to decoded entries `es`.
fn edit_entries(es: &mut Entries, key: &[u8], change: Change<'_>) -> Edit {
    let (i, exists) = es.search(key);
    let old = |es: &Entries| chain_of(es.value(i));
    match change {
        Change::Put(value, stamps) if exists => {
            let o = old(es);
            es.set_value(i, value, stamps);
            Edit::Done(o)
        }
        Change::Put(value, stamps) => {
            es.insert(i, key, value, stamps);
            Edit::Done(None)
        }
        Change::Restamp(deleted) if exists => {
            let stamps = Stamps {
                deleted,
                ..es.stamps(i)
            };
            es.set_stamps(i, stamps);
            Edit::Done(None)
        }
        Change::Delete if exists => {
            let o = old(es);
            es.remove(i);
            Edit::Done(o)
        }
        Change::Delete | Change::Restamp(_) => Edit::NotFound,
    }
}

/// Decodes the whole leaf into `es`, dropping every `created_ts` at or
/// below `horizon` (0: none), and applies `change` there, for a split or a
/// rewrite. Returns `None` for a malformed leaf.
///
/// A delete can need a split too: removing an entry moves every later
/// restart point by one entry, and the entry that becomes a restart point
/// stores its whole key, so the leaf can grow.
pub(crate) fn leaf_decode_with(
    p: &[u8],
    key: &[u8],
    change: Change<'_>,
    es: &mut Entries,
    horizon: u64,
) -> Option<Edit> {
    leaf_decode_frozen(p, 0, es, horizon)?;
    Some(edit_entries(es, key, change))
}

/// Whether the leaf holds a `created_ts` at or below `horizon`, which a
/// rewrite of the leaf drops (TS-14: stamps are frozen when a page is next
/// rewritten). `None` for a malformed leaf.
pub(crate) fn leaf_has_frozen(p: &[u8], horizon: u64) -> Option<bool> {
    if horizon == 0 {
        return Some(false);
    }
    let v = leaf_view(p)?;
    let mut at = v.start;
    for _ in 0..v.count {
        let e = raw_entry(p, at, v.end)?;
        if e.stamps.created != 0 && e.stamps.created <= horizon {
            return Some(true);
        }
        at = e.next;
    }
    Some(false)
}

/// Rewrites the whole leaf with `change` applied for `key` and every
/// `created_ts` at or below `horizon` dropped, keeping its place (tree,
/// high key, right link). Leaves the page unchanged and returns
/// [`Applied::Full`] if the entries do not fit, [`Applied::NotFound`] if a
/// delete or delete stamp finds no such key.
pub(crate) fn leaf_rewrite(
    p: &mut [u8],
    key: &[u8],
    change: Change<'_>,
    es: &mut Entries,
    enc: &mut Encoder,
    horizon: u64,
) -> Option<Applied> {
    let freed = match leaf_decode_with(p, key, change, es, horizon)? {
        Edit::Done(freed) => freed,
        Edit::NotFound => return Some(Applied::NotFound),
    };
    let n = es.len();
    let hk = high_key(p).map(<[u8]>::to_vec);
    let place = Place {
        tree: page::tree(p),
        level: 0,
        high_key: hk.as_deref(),
        right: right(p),
    };
    // Check the fit before touching the page, so a full leaf is unchanged.
    if es.body_len(0..n) + hk.as_ref().map_or(0, Vec::len) > USABLE {
        return Some(Applied::Full);
    }
    let ok = write_leaf(p, place, es, 0..n, enc);
    debug_assert!(ok, "fit checked above");
    Some(Applied::Done(freed))
}

/// Applies `change` for `key` to a leaf in place, as a write batch does
/// and as redo of a leaf record does (TS-09 Determinism): when the leaf
/// holds a `created_ts` at or below `horizon`, the whole leaf is rewritten
/// without it ([`leaf_rewrite`]); otherwise only the entries the change
/// moves are re-encoded ([`leaf_apply`]). The outcome depends only on the
/// page and the arguments. `None` for a malformed leaf.
pub(crate) fn leaf_change(
    p: &mut [u8],
    key: &[u8],
    change: Change<'_>,
    es: &mut Entries,
    enc: &mut Encoder,
    horizon: u64,
) -> Option<Applied> {
    if leaf_has_frozen(p, horizon)? {
        leaf_rewrite(p, key, change, es, enc, horizon)
    } else {
        leaf_apply(p, key, change, enc)
    }
}

/// The shortest separator `s` with `left < s <= right`: the prefix of
/// `right` one byte past the common prefix (suffix truncation: PostgreSQL
/// `_bt_truncate`, R-PG `src/backend/access/nbtree/nbtutils.c`; LevelDB
/// `FindShortestSeparator`).
pub(crate) fn separator<'a>(left: &[u8], right: &'a [u8]) -> &'a [u8] {
    debug_assert!(left < right);
    &right[..(common_prefix(left, right) + 1).min(right.len())]
}

/// Fraction of a leaf the left page keeps when the right-most leaf splits
/// (TS-06: 90 %; PostgreSQL `BTREE_DEFAULT_FILLFACTOR`).
pub(crate) const RIGHTMOST_FILL: f64 = 0.90;

/// Chooses where a leaf of entries `es` splits: the left page takes
/// `0..s`. `rightmost`: the leaf is the right-most of its level, so the
/// left page is left 90 % full (TS-06). Otherwise the bytes are balanced.
/// Both pages fit, with the high keys they get. Returns `None` if no split
/// point fits.
pub(crate) fn leaf_split_point(es: &Entries, rightmost: bool, old_hk_len: usize) -> Option<usize> {
    let n = es.len();
    if n < 2 {
        return None;
    }
    // Encoded sizes as one stream from entry 0: exact for every left part.
    let mut prefix = Vec::with_capacity(n + 1);
    prefix.push(0usize);
    for i in 0..n {
        let b = es.encoded_len(i, i % RESTART_INTERVAL == 0);
        prefix.push(prefix[i] + b);
    }
    let left_bytes = |s: usize| {
        prefix[s] + 2 * s.div_ceil(RESTART_INTERVAL) + separator(es.key(s - 1), es.key(s)).len()
    };
    let right_fits = |s: usize| es.body_len(s..n) + old_hk_len <= USABLE;
    let fits = |s: usize| left_bytes(s) <= USABLE && right_fits(s);
    let total = prefix[n] + 2 * n.div_ceil(RESTART_INTERVAL);
    let target = if rightmost {
        (USABLE as f64 * RIGHTMOST_FILL) as usize
    } else {
        total / 2
    };
    // The last split point whose left page stays within the target.
    let mut s0 = (1..n).rev().find(|&s| left_bytes(s) <= target).unwrap_or(1);
    // Balanced split: take one more entry if that is closer to half.
    if !rightmost
        && s0 + 1 < n
        && left_bytes(s0 + 1).abs_diff(target) < left_bytes(s0).abs_diff(target)
    {
        s0 += 1;
    }
    // The nearest split point that fits, s0 first.
    let candidates = (0..n).flat_map(|d| [s0.checked_sub(d), s0.checked_add(d + 1)]);
    candidates
        .flatten()
        .filter(|&s| s >= 1 && s < n)
        .take(2 * n)
        .find(|&s| fits(s))
}

// ---------------------------------------------------------------------------
// Inner pages.

/// Decoded keys and children of an inner page.
#[derive(Debug, Default)]
pub(crate) struct Pivots {
    bytes: Vec<u8>,
    keys: Vec<Range<u32>>,
    /// Children: `children[0]` is the left-most, `children[i + 1]` follows
    /// key `i`.
    children: Vec<u64>,
}

impl Pivots {
    pub(crate) fn clear(&mut self) {
        self.bytes.clear();
        self.keys.clear();
        self.children.clear();
    }

    /// Keys.
    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    /// Key `i`.
    pub(crate) fn key(&self, i: usize) -> &[u8] {
        let r = &self.keys[i];
        &self.bytes[r.start as usize..r.end as usize]
    }

    /// Child `i` (0 is the left-most).
    pub(crate) fn child(&self, i: usize) -> u64 {
        self.children[i]
    }

    /// Children.
    pub(crate) fn children(&self) -> &[u64] {
        &self.children
    }

    /// Starts with only a left-most child.
    pub(crate) fn reset(&mut self, leftmost: u64) {
        self.clear();
        self.children.push(leftmost);
    }

    /// Appends a key and the child after it.
    pub(crate) fn push(&mut self, key: &[u8], child: u64) {
        let at = self.bytes.len() as u32;
        self.bytes.extend_from_slice(key);
        self.keys.push(at..self.bytes.len() as u32);
        self.children.push(child);
    }

    /// Inserts key `key` and child `child` after child `i`.
    pub(crate) fn insert_after_child(&mut self, i: usize, key: &[u8], child: u64) {
        let at = self.bytes.len() as u32;
        self.bytes.extend_from_slice(key);
        self.keys.insert(i, at..self.bytes.len() as u32);
        self.children.insert(i + 1, child);
    }

    /// Removes child `i` and gives its key range to child `i + 1`: the key
    /// that starts child `i + 1` is removed, and child `i + 1` moves into
    /// position `i` (PostgreSQL page deletion, R-PG
    /// `src/backend/access/nbtree/README` "Deleting entire pages").
    pub(crate) fn remove_child_into_right(&mut self, i: usize) {
        self.keys.remove(i);
        self.children.remove(i);
    }

    /// Bytes of the body for keys `range` (slots and cells).
    fn body_len(&self, range: Range<usize>) -> usize {
        range.map(|i| 2 + 2 + self.key(i).len() + 8).sum()
    }
}

/// Decodes an inner page into `out`.
pub(crate) fn inner_decode(p: &[u8], out: &mut Pivots) -> Option<()> {
    out.reset(u64_at(p, LEFTMOST));
    let start = body_start(p)?;
    let n = count(p);
    if start + 2 * n > PAGE_SIZE {
        return None;
    }
    for i in 0..n {
        let (k, child) = inner_cell(p, start, i)?;
        out.push(k, child);
    }
    Some(())
}

/// Key and child of slot `i`.
fn inner_cell(p: &[u8], start: usize, i: usize) -> Option<(&[u8], u64)> {
    let (at, len) = cell_at(p, start, i)?;
    Some((&p[at..at + len], u64_at(p, at + len)))
}

/// Offset and length of the key of slot `i`, which the child follows.
#[inline]
fn cell_at(p: &[u8], start: usize, i: usize) -> Option<(usize, usize)> {
    let at = usize::from(u16_at(p, start + 2 * i));
    if at + 2 > PAGE_SIZE {
        return None;
    }
    let len = usize::from(u16_at(p, at));
    if len > MAX_KEY || at + 2 + len + 8 > PAGE_SIZE {
        return None;
    }
    Some((at + 2, len))
}

/// The child of an inner page to follow for `key`, and its position
/// (0 = left-most): the child after the last key at most `key`.
pub(crate) fn inner_child(p: &[u8], key: &[u8]) -> Option<(usize, u64)> {
    child_in(p, key, 0, false)
}

/// [`inner_child`] for a key at or above the one whose child is at position
/// `from`: a search in growing steps from there, so that the next of many
/// ascending keys costs a comparison or two (J. L. Bentley and A. C. Yao, "An
/// almost optimal algorithm for unbounded searching", 1976).
pub(crate) fn inner_child_from(p: &[u8], key: &[u8], from: usize) -> Option<(usize, u64)> {
    child_in(p, key, from, true)
}

/// The search of [`inner_child`] and, if `near`, of [`inner_child_from`].
#[inline(always)]
fn child_in(p: &[u8], key: &[u8], from: usize, near: bool) -> Option<(usize, u64)> {
    let start = body_start(p)?;
    let n = count(p);
    if start + 2 * n > PAGE_SIZE {
        return None;
    }
    // A length known to the compiler: most bounds checks below go.
    let p: &[u8; PAGE_SIZE] = p.try_into().ok()?;
    let probe = Probe::new(key);
    let (mut lo, mut hi) = (from, n);
    // How far beyond `lo` to look, while no key above `key` was met.
    let mut step = usize::from(near);
    while lo < hi {
        let mid = if step > 0 {
            (lo + step - 1).min(hi - 1)
        } else {
            (lo + hi) / 2
        };
        let (at, len) = cell_at(p, start, mid)?;
        // The child follows the key, so eight bytes from its start are in
        // the page: those past a shorter key are cleared, as in `head`.
        let mut h = u64::from_be_bytes(p[at..at + 8].try_into().expect("8 bytes"));
        if len < 8 {
            h &= !(u64::MAX >> (8 * len));
        }
        if probe.is_at_or_above(&p[at..at + len], h) {
            lo = mid + 1;
            step *= 2;
        } else {
            hi = mid;
            step = 0;
        }
    }
    if lo == 0 {
        Some((0, u64_at(p, LEFTMOST)))
    } else {
        Some((lo, inner_cell(p, start, lo - 1)?.1))
    }
}

/// Writes an inner page from keys `range` of `pv`, with left-most child
/// `leftmost`. Returns `false` if it does not fit.
pub(crate) fn write_inner(
    p: &mut [u8],
    at: Place<'_>,
    leftmost: u64,
    pv: &Pivots,
    range: Range<usize>,
) -> bool {
    let start = BODY + at.high_key.map_or(0, <[u8]>::len);
    if start + pv.body_len(range.clone()) > PAGE_SIZE {
        return false;
    }
    init_tree_page(p, PageType::Inner, at.tree, at.level, at.high_key, at.right);
    put_u64(p, LEFTMOST, leftmost);
    put_u16(p, COUNT, range.len() as u16);
    let mut heap = PAGE_SIZE;
    for (slot, i) in range.enumerate() {
        let k = pv.key(i);
        heap -= 2 + k.len() + 8;
        put_u16(p, heap, k.len() as u16);
        p[heap + 2..heap + 2 + k.len()].copy_from_slice(k);
        put_u64(p, heap + 2 + k.len(), pv.child(i + 1));
        put_u16(p, start + 2 * slot, heap as u16);
    }
    true
}

/// Chooses the key of an overfull inner page that moves up: the left page
/// keeps keys `0..m`, the right page gets child `m + 1` as left-most and
/// keys `m + 1..`. Balances bytes; both pages fit. `None` if no key fits.
pub(crate) fn inner_split_point(pv: &Pivots, old_hk_len: usize) -> Option<usize> {
    let n = pv.len();
    if n < 3 {
        return None;
    }
    let total = pv.body_len(0..n);
    let fits = |m: usize| {
        BODY + pv.key(m).len() + pv.body_len(0..m) <= PAGE_SIZE
            && BODY + old_hk_len + pv.body_len(m + 1..n) <= PAGE_SIZE
    };
    let mut acc = 0;
    let mut m0 = 1;
    for i in 0..n {
        acc += pv.body_len(i..i + 1);
        if acc * 2 >= total {
            m0 = i.clamp(1, n - 2);
            break;
        }
    }
    (0..n)
        .flat_map(|d| [m0.checked_sub(d), m0.checked_add(d + 1)])
        .flatten()
        .filter(|&m| m >= 1 && m + 1 < n)
        .take(2 * n)
        .find(|&m| fits(m))
}

/// The left-most child of an inner page.
pub(crate) fn leftmost(p: &[u8]) -> u64 {
    u64_at(p, LEFTMOST)
}

// ---------------------------------------------------------------------------
// Overflow pages.

/// Writes an overflow page holding `data`, linked to `next`.
pub(crate) fn write_overflow(p: &mut [u8], tree: u64, next: u64, data: &[u8]) {
    debug_assert!(data.len() <= OVERFLOW_CAP);
    page::init(p, PageType::Overflow, tree);
    put_u64(p, OVF_NEXT, next);
    p[OVF_LEN..OVF_LEN + 4].copy_from_slice(&(data.len() as u32).to_le_bytes());
    p[OVF_DATA..OVF_DATA + data.len()].copy_from_slice(data);
}

/// The next page and the bytes of an overflow page, or `None` if malformed.
pub(crate) fn overflow(p: &[u8]) -> Option<(u64, &[u8])> {
    let len = u32::from_le_bytes(p[OVF_LEN..OVF_LEN + 4].try_into().expect("4 bytes")) as usize;
    if len > OVERFLOW_CAP {
        return None;
    }
    Some((u64_at(p, OVF_NEXT), &p[OVF_DATA..OVF_DATA + len]))
}

// ---------------------------------------------------------------------------
// Whole-leaf iteration, for the integrity check and tests.

/// One entry of a leaf, as [`leaf_entries`] reports it.
pub(crate) struct LeafEntry<'a> {
    /// Whether the entry is stored as a restart point.
    pub(crate) restart: bool,
    /// The full key.
    pub(crate) key: &'a [u8],
    /// The value.
    pub(crate) value: Value<'a>,
    /// The stamps.
    pub(crate) stamps: Stamps,
}

/// Calls `f` with every entry of a leaf in stored order, checking the
/// encoding: restart points exactly at every 16th entry with their offsets
/// in the restart array, and the stream ending at the stored end. Returns a
/// description of the first format error.
pub(crate) fn leaf_entries(
    p: &[u8],
    mut f: impl FnMut(usize, LeafEntry<'_>),
) -> Result<LeafView, String> {
    let v = leaf_view(p).ok_or("malformed leaf header")?;
    let mode = keys(p);
    let mut at = v.start;
    let mut key = Vec::new();
    for i in 0..v.count {
        let restart = i % RESTART_INTERVAL == 0;
        if restart && v.restart(p, i / RESTART_INTERVAL) != Some(at) {
            return Err(format!("restart point {} is not at entry {i}", i / 16));
        }
        let e = raw_entry(p, at, v.end).ok_or_else(|| format!("entry {i} is malformed"))?;
        if (restart && e.shared != 0) || rebuild(mode, &mut key, p, &e).is_none() {
            return Err(format!("entry {i} has a bad shared length {}", e.shared));
        }
        f(
            i,
            LeafEntry {
                restart,
                key: &key,
                value: value_of(p, e.value),
                stamps: e.stamps,
            },
        );
        at = e.next;
    }
    if at != v.end {
        return Err(format!("entry stream ends at {at}, not {}", v.end));
    }
    Ok(v)
}

/// Calls `f` with every key and child of an inner page, in slot order.
pub(crate) fn inner_entries(p: &[u8], mut f: impl FnMut(&[u8], u64)) -> Result<(), String> {
    let start = body_start(p).ok_or("malformed high-key length")?;
    let n = count(p);
    if start + 2 * n > PAGE_SIZE {
        return Err(format!("{n} slots do not fit"));
    }
    for i in 0..n {
        let (k, c) = inner_cell(p, start, i).ok_or_else(|| format!("cell {i} is malformed"))?;
        f(k, c);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::lpg_test;

    fn leaf_with(keys: &[&[u8]]) -> Vec<u8> {
        let mut es = Entries::default();
        for k in keys {
            es.push(k, Value::Inline(b"v"));
        }
        let mut p = vec![0u8; PAGE_SIZE];
        let mut enc = Encoder::default();
        let at = Place {
            tree: 1,
            level: 0,
            high_key: None,
            right: NONE,
        };
        assert!(write_leaf(&mut p, at, &es, 0..es.len(), &mut enc));
        p
    }

    /// rmp #75, #77, TS-06 Stamp encoding (format version 2): the tag is
    /// `value_len << 4 | bits`, and bit 3 marks a version entry.
    #[test]
    fn the_tag_shifts_the_value_length_by_four_and_bit_3_marks_a_version_entry() {
        let mut p = leaf_with(&[b"k"]);
        let mut buf = Vec::new();
        // The body starts after the 50-byte header (no high key): `shared`
        // 0, `unshared` 1, then the tag of a 1-byte inline value.
        assert_eq!(p[50..53], [0, 1, 1 << TAG_SHIFT]);
        assert!(matches!(
            leaf_get(&p, b"k", &mut buf),
            Some(Found::Hit(Value::Inline(b"v"), Stamps::NONE))
        ));
        p[52] |= TAG_VERSION as u8;
        let version = Stamps {
            version: true,
            ..Stamps::NONE
        };
        assert!(matches!(
            leaf_get(&p, b"k", &mut buf),
            Some(Found::Hit(Value::Inline(b"v"), st)) if st == version
        ));
        // Encoding sets the bit back, and the length of the tag is the
        // same: the bit is below the shifted length.
        let mut es = Entries::default();
        es.push_stamped(b"k", Value::Inline(b"v"), version);
        let q = {
            let mut q = vec![0u8; PAGE_SIZE];
            let at = Place {
                tree: 1,
                level: 0,
                high_key: None,
                right: NONE,
            };
            assert!(write_leaf(&mut q, at, &es, 0..1, &mut Encoder::default()));
            q
        };
        assert_eq!(q[50..53], p[50..53]);
    }

    #[test]
    fn varints_round_trip() {
        for v in [
            0,
            1,
            127,
            128,
            300,
            16_383,
            16_384,
            u64::from(u32::MAX),
            u64::MAX,
        ] {
            let mut out = Vec::new();
            put_varint(&mut out, v);
            assert_eq!(out.len(), varint_len(v), "{v}");
            let mut at = 0;
            assert_eq!(get_varint(&out, &mut at, out.len()), Some(v));
            assert_eq!(at, out.len());
            let mut at = 0;
            assert_eq!(get_varint(&out, &mut at, out.len() - 1), None);
        }
    }

    #[test]
    fn restart_points_hold_full_keys_every_16_entries() {
        let keys: Vec<Vec<u8>> = (0..40u32)
            .map(|i| format!("key-{i:04}").into_bytes())
            .collect();
        let refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
        let p = leaf_with(&refs);
        let mut seen = Vec::new();
        let v = leaf_entries(&p, |i, e| {
            assert_eq!(e.restart, i % 16 == 0);
            seen.push(e.key.to_vec());
        })
        .unwrap();
        assert_eq!(seen, keys);
        assert_eq!(v.count(), 40);
        // Shared prefixes: "key-00" for most entries, so a delta entry is
        // much shorter than a restart point.
        assert!(v.used_bytes() < 40 * 8);
        let mut buf = Vec::new();
        for k in &keys {
            assert!(matches!(
                leaf_get(&p, k, &mut buf),
                Some(Found::Hit(Value::Inline(b"v"), Stamps::NONE))
            ));
        }
        assert!(matches!(leaf_get(&p, b"key-", &mut buf), Some(Found::Miss)));
        assert!(matches!(
            leaf_get(&p, b"key-0039x", &mut buf),
            Some(Found::Miss)
        ));
        assert!(matches!(leaf_get(&p, b"zzz", &mut buf), Some(Found::Miss)));
    }

    #[test]
    fn apply_keeps_every_16th_entry_a_restart_point() {
        let mut p = leaf_with(&[]);
        let mut enc = Encoder::default();
        // Inserts in descending order shift every later entry each time.
        for i in (0..100u32).rev() {
            let k = format!("{i:05}");
            let r = leaf_apply(
                &mut p,
                k.as_bytes(),
                Change::Put(Value::Inline(&[]), Stamps::NONE),
                &mut enc,
            );
            assert_eq!(r, Some(Applied::Done(None)));
        }
        for i in (0..100u32).step_by(3) {
            let k = format!("{i:05}");
            let r = leaf_apply(&mut p, k.as_bytes(), Change::Delete, &mut enc);
            assert_eq!(r, Some(Applied::Done(None)));
        }
        let r = leaf_apply(&mut p, b"00000", Change::Delete, &mut enc);
        assert_eq!(r, Some(Applied::NotFound));
        let mut keys = Vec::new();
        leaf_entries(&p, |i, e| {
            assert_eq!(e.restart, i % 16 == 0);
            keys.push(String::from_utf8(e.key.to_vec()).unwrap());
        })
        .unwrap();
        let expected: Vec<String> = (0..100u32)
            .filter(|i| i % 3 != 0)
            .map(|i| format!("{i:05}"))
            .collect();
        assert_eq!(keys, expected);
    }

    #[test]
    fn full_leaf_is_left_unchanged() {
        let mut p = leaf_with(&[]);
        let mut enc = Encoder::default();
        let big = vec![7u8; MAX_INLINE];
        let mut i = 0u32;
        loop {
            let k = i.to_be_bytes();
            let before = p.clone();
            match leaf_apply(
                &mut p,
                &k,
                Change::Put(Value::Inline(&big), Stamps::NONE),
                &mut enc,
            )
            .unwrap()
            {
                Applied::Done(_) => i += 1,
                Applied::Full => {
                    assert_eq!(p, before);
                    break;
                }
                Applied::NotFound => unreachable!(),
            }
        }
        assert_eq!(i, 3);
    }

    #[test]
    fn common_prefix_matches_the_bytewise_definition() {
        let base: Vec<u8> = (0..40u8).collect();
        for len_a in [0, 1, 7, 8, 9, 16, 29, 40] {
            for len_b in [0, 5, 8, 17, 29, 40] {
                for flip in 0..40 {
                    let a = &base[..len_a];
                    let mut b = base[..len_b].to_vec();
                    if flip < len_b {
                        b[flip] ^= 0x80;
                    }
                    let expected = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
                    assert_eq!(common_prefix(a, &b), expected, "{len_a} {len_b} {flip}");
                }
            }
        }
    }

    #[test]
    fn separator_is_shortest_between() {
        assert_eq!(separator(b"abc", b"abd"), b"abd");
        assert_eq!(separator(b"ab", b"abzz"), b"abz");
        assert_eq!(separator(b"a", b"b123"), b"b");
        assert_eq!(separator(b"", b"x"), b"x");
    }

    #[test]
    fn inner_pages_route_keys() {
        let mut pv = Pivots::default();
        pv.reset(10);
        pv.push(b"g", 11);
        pv.push(b"p", 12);
        let mut p = vec![0u8; PAGE_SIZE];
        let at = Place {
            tree: 3,
            level: 1,
            high_key: Some(b"z"),
            right: 99,
        };
        assert!(write_inner(&mut p, at, 10, &pv, 0..2));
        assert_eq!(inner_child(&p, b"a"), Some((0, 10)));
        assert_eq!(inner_child(&p, b"g"), Some((1, 11)));
        assert_eq!(inner_child(&p, b"o"), Some((1, 11)));
        assert_eq!(inner_child(&p, b"p"), Some((2, 12)));
        assert_eq!(high_key(&p), Some(&b"z"[..]));
        assert!(beyond_high_key(&p, b"z"));
        assert!(!beyond_high_key(&p, b"y"));
        assert_eq!((right(&p), level(&p), leftmost(&p)), (99, 1, 10));
        let mut back = Pivots::default();
        inner_decode(&p, &mut back).unwrap();
        assert_eq!(back.children(), [10, 11, 12]);
        back.remove_child_into_right(1);
        assert_eq!(back.children(), [10, 12]);
        assert_eq!(back.key(0), b"g");
    }

    /// Applies `change` with [`leaf_apply`] and with the full re-encode to
    /// copies of `p`; asserts equal outcomes and byte-identical pages, and
    /// returns them.
    fn apply_both(p: &[u8], key: &[u8], change: Change<'_>) -> (Option<Applied>, Vec<u8>) {
        let (mut a, mut b) = (p.to_vec(), p.to_vec());
        let ra = leaf_apply(&mut a, key, change, &mut Encoder::default());
        let rb = leaf_apply_reencode(
            &mut b,
            key,
            change,
            &mut Entries::default(),
            &mut Encoder::default(),
        );
        assert_eq!(ra, rb, "outcome for {key:?} {change:?}");
        assert!(a == b, "page bytes differ for {key:?} {change:?}");
        if !matches!(ra, Some(Applied::Done(_))) {
            assert!(a == p, "page changed without a change applied");
        }
        (ra, a)
    }

    fn used(p: &[u8]) -> usize {
        leaf_view(p).unwrap().used_bytes()
    }

    lpg_test! {
        /// The copying [`leaf_apply`] writes the same bytes as decoding and
        /// re-encoding the tail, on random leaves: short keys over a small
        /// alphabet and keys with a 150-byte common prefix (two-byte shared
        /// varints), inline values of up to 300 bytes (two-byte tags) and
        /// overflow values, high key or none, random stamps (TS-06: none, a
        /// `created_ts`, a `deleted_ts`, both, of one to six varint bytes);
        /// random inserts, replacements, deletes, delete stamps, and deletes
        /// and delete stamps of absent keys, 1 000 per leaf, until leaves are
        /// full. Every key keeps the stamps last written.
        fn apply_matches_the_full_reencode(ctx) {
            use rand::RngExt;
            use rand::rngs::ChaCha8Rng;
            let mut rng = ctx.stream("leaves");
            let (mut grow_deletes, mut full_puts, mut shifted, mut ops) = (0, 0, 0, 0);
            let mut restamps = 0;
            for trial in 0..120 {
                let long = trial % 2 == 1;
                let hk: Option<&[u8]> = if trial % 3 == 0 { Some(b"zz") } else { None };
                let mut p = vec![0u8; PAGE_SIZE];
                let at = Place {
                    tree: 1,
                    level: 0,
                    high_key: hk,
                    right: NONE,
                };
                assert!(write_leaf(
                    &mut p,
                    at,
                    &Entries::default(),
                    0..0,
                    &mut Encoder::default()
                ));
                let mut model = std::collections::BTreeMap::<Vec<u8>, Stamps>::new();
                let vbuf = vec![9u8; 300];
                for _ in 0..1000 {
                    let mut key = if long && rng.random_range(0..4) > 0 {
                        vec![b'p'; 150]
                    } else {
                        Vec::new()
                    };
                    for _ in 0..rng.random_range(1..10) {
                        key.push(b"abc"[rng.random_range(0..3)]);
                    }
                    let value = match rng.random_range(0..20) {
                        0 => Value::Overflow {
                            len: rng.random_range(3000..1 << 40),
                            first: rng.random(),
                        },
                        1 | 2 => Value::Inline(&vbuf[..rng.random_range(64..300)]),
                        _ => Value::Inline(&vbuf[..rng.random_range(0..20)]),
                    };
                    let stamp = |rng: &mut ChaCha8Rng| match rng.random_range(0..3) {
                        0 => rng.random_range(1..128),
                        1 => rng.random_range(128..1 << 20),
                        _ => rng.random_range(1 << 20..1 << 42),
                    };
                    let stamps = match rng.random_range(0..5) {
                        0 => Stamps::NONE,
                        1 => Stamps::new(stamp(&mut rng), 0),
                        2 => Stamps::new(stamp(&mut rng), stamp(&mut rng)),
                        3 => Stamps {
                            version: true,
                            ..Stamps::new(stamp(&mut rng), stamp(&mut rng))
                        },
                        _ => Stamps::new(0, stamp(&mut rng)),
                    };
                    // 0: put, 1: delete, 2: delete stamp.
                    let kind = if model.is_empty() {
                        0
                    } else {
                        [0, 0, 0, 1, 2][rng.random_range(0..5)]
                    };
                    if kind > 0 && rng.random_range(0..4) > 0 {
                        // An existing key, picked by position.
                        let n = rng.random_range(0..model.len());
                        key = model.keys().nth(n).unwrap().clone();
                    }
                    let restamp = stamp(&mut rng);
                    let change = match kind {
                        0 => Change::Put(value, stamps),
                        1 => Change::Delete,
                        _ => Change::Restamp(restamp),
                    };
                    let before = used(&p);
                    let pos = model.range::<Vec<u8>, _>(..&key).count();
                    let (r, after) = apply_both(&p, &key, change);
                    ops += 1;
                    match (r, kind) {
                        (Some(Applied::Done(_)), 1) => {
                            model.remove(&key);
                            if used(&after) > before {
                                grow_deletes += 1;
                            }
                            shifted += usize::from(model.len() - pos >= RESTART_INTERVAL);
                        }
                        (Some(Applied::Done(_)), 0) => {
                            if model.insert(key, stamps).is_none() {
                                shifted += usize::from(model.len() - pos > RESTART_INTERVAL);
                            }
                        }
                        (Some(Applied::Done(_)), _) => {
                            model.get_mut(&key).expect("restamped key exists").deleted = restamp;
                            restamps += 1;
                        }
                        (Some(Applied::NotFound), k) => assert!(k > 0 && !model.contains_key(&key)),
                        (Some(Applied::Full), 0) => full_puts += 1,
                        _ => {}
                    }
                    p = after;
                }
                let mut keys = Vec::new();
                leaf_entries(&p, |i, e| {
                    assert_eq!(e.restart, i % RESTART_INTERVAL == 0);
                    keys.push((e.key.to_vec(), e.stamps));
                })
                .unwrap();
                assert_eq!(keys, model.into_iter().collect::<Vec<_>>());
            }
            assert!(restamps > 1000, "{restamps} delete stamps applied");
            // Non-vacuity: the cases the copying path must get right occurred.
            assert!(grow_deletes > 50, "{grow_deletes} deletes grew a leaf");
            assert!(full_puts > 50, "{full_puts} puts did not fit");
            assert!(
                shifted > ops / 4,
                "{shifted} of {ops} changes moved a boundary"
            );
        }
    }

    /// A delete that makes entries with long shared prefixes restart points
    /// grows the leaf, and with enough later groups no longer fits: both
    /// paths agree byte for byte, and the full leaf is left unchanged.
    #[test]
    fn deletes_that_grow_the_leaf_match_the_full_reencode() {
        // Group m: 16 keys `m`, 600 × 'x', two digits. The restart key
        // shares nothing with its predecessor and 602 bytes with its
        // successor, so each boundary that moves adds about 600 bytes.
        let keys: Vec<Vec<u8>> = (0..10u8)
            .flat_map(|m| {
                (0..16u8).map(move |j| {
                    let mut k = vec![b'a' + m];
                    k.extend_from_slice(&[b'x'; 600]);
                    k.extend_from_slice(format!("{j:02}").as_bytes());
                    k
                })
            })
            .collect();
        let refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
        let p = leaf_with(&refs);
        // One later boundary: the leaf grows and still fits.
        let k = &keys[16 * 8 + 1];
        let (r, after) = apply_both(&p, k, Change::Delete);
        assert_eq!(r, Some(Applied::Done(None)));
        assert!(
            used(&after) > used(&p) + 500,
            "{} {}",
            used(&after),
            used(&p)
        );
        // Nine later boundaries: it does not fit.
        let (r, _) = apply_both(&p, &keys[1], Change::Delete);
        assert_eq!(r, Some(Applied::Full));
    }

    /// The adjacency key of fields `(node, direction, type, neighbour,
    /// edge)` (TS-06).
    fn adj(f: [u64; 5]) -> Vec<u8> {
        let mut k = vec![0u8; ADJ_KEY_LEN];
        put_adj(&mut k, f);
        k
    }

    /// A seeded set of adjacency keys, sorted: few nodes with many edges,
    /// both directions, small and very large edge types, neighbours and
    /// edge identifiers over the whole `u64` range; with `odd`, also keys
    /// that the field-delta form cannot hold (another length, direction 2,
    /// an edge type from 2⁶³), which are stored whole (code 0); with
    /// `narrow`, every key has direction 0 and type 1, so the first key of
    /// a node repeats the direction and type of the key before it (code 5).
    fn adj_set(
        rng: &mut rand::rngs::ChaCha8Rng,
        n: usize,
        odd: bool,
        narrow: bool,
    ) -> Vec<Vec<u8>> {
        use rand::RngExt;
        let mut set = std::collections::BTreeSet::new();
        let nodes: Vec<u64> = (0..rng.random_range(2..6))
            .map(|_| match rng.random_range(0..3) {
                0 => rng.random_range(0..100),
                1 => rng.random(),
                _ => u64::MAX - rng.random_range(0..3),
            })
            .collect();
        while set.len() < n {
            let node = nodes[rng.random_range(0..nodes.len())];
            let ty = match rng.random_range(0..4) {
                0 => rng.random_range(0..4),
                1 => rng.random_range(0..1 << 20),
                2 => (1 << 63) - 1,
                _ => rng.random_range(0..1 << 63),
            };
            let big = |rng: &mut rand::rngs::ChaCha8Rng| match rng.random_range(0..3) {
                0 => rng.random_range(0..1000),
                1 => rng.random(),
                _ => u64::MAX,
            };
            let k = match rng.random_range(0..40) {
                0 if odd => {
                    let mut k = adj([node, 0, ty, big(rng), big(rng)]);
                    k[8] = 2;
                    k
                }
                1 if odd => adj([node, 1, (1 << 63) + rng.random_range(0..9), 5, 6]),
                2 if odd => {
                    let mut k = node.to_be_bytes().to_vec();
                    k.extend_from_slice(&[7; 5]);
                    k
                }
                _ if narrow => adj([node, 0, 1, big(rng), big(rng)]),
                _ => adj([node, rng.random_range(0..2), ty, big(rng), big(rng)]),
            };
            set.insert(k);
        }
        set.into_iter().collect()
    }

    lpg_test! {
        /// TS-06 field-delta leaves (rmp #32): for seeded key sets, a leaf of
        /// adjacency keys written with [`Keys::Fields`] decodes to exactly the
        /// keys encoded, through every reader (whole-leaf iteration, point
        /// lookups, a scan from each key, the decoder of rewrites).
        /// Non-vacuity: entries were stored as field deltas with each code, and
        /// the odd keys whole. Space is not asserted: it is Sprint 6's
        /// measurement (a full-range `u64` takes a 10-byte varint).
        fn field_delta_leaves_decode_to_the_keys_encoded(ctx) {
            let seed = ctx.seed_text();
            let mut rng = ctx.stream("key-sets");
            let mut codes = [0usize; 8];
            for trial in 0..300 {
                let odd = trial % 3 == 0;
                let keys = adj_set(&mut rng, 1 + trial % 150, odd, trial % 4 == 1);
                let leaf = |mode: Keys| {
                    let mut es = Entries::default();
                    es.set_keys(mode);
                    for k in &keys {
                        es.push(k, Value::Inline(&[]));
                    }
                    let mut p = vec![0u8; PAGE_SIZE];
                    let at = Place {
                        tree: 9,
                        level: 0,
                        high_key: None,
                        right: NONE,
                    };
                    assert!(write_leaf(
                        &mut p,
                        at,
                        &es,
                        0..es.len(),
                        &mut Encoder::default()
                    ));
                    p
                };
                let p = leaf(Keys::Fields);
                assert_eq!(super::keys(&p), Keys::Fields);
                let mut got = Vec::new();
                let v = leaf_entries(&p, |i, e| {
                    assert_eq!(e.restart, i % RESTART_INTERVAL == 0);
                    got.push(e.key.to_vec());
                })
                .unwrap();
                assert_eq!(got, keys, "seed {seed} trial {trial}");
                // The stored code of each entry.
                let mut at = v.start;
                for i in 0..v.count {
                    let e = raw_entry(&p, at, v.end).unwrap();
                    if i % RESTART_INTERVAL != 0 {
                        codes[e.shared] += 1;
                    }
                    at = e.next;
                }
                let mut buf = Vec::new();
                for k in &keys {
                    assert!(matches!(
                        leaf_get(&p, k, &mut buf),
                        Some(Found::Hit(Value::Inline(&[]), Stamps::NONE))
                    ));
                    let mut from = Vec::new();
                    leaf_for_each_from(&p, k, &mut buf, |key, _, _| {
                        from.push(key.to_vec());
                        true
                    })
                    .unwrap();
                    let i = keys.iter().position(|x| x == k).unwrap();
                    assert_eq!(from, keys[i..], "seed {seed} trial {trial}");
                }
                let mut es = Entries::default();
                leaf_decode(&p, 0, &mut es).unwrap();
                assert_eq!(es.keys, Keys::Fields);
                let decoded: Vec<Vec<u8>> = (0..es.len()).map(|i| es.key(i).to_vec()).collect();
                assert_eq!(decoded, keys);
                // The prefix form holds the same keys.
                let mut got = Vec::new();
                leaf_entries(&leaf(Keys::Prefix), |_, e| got.push(e.key.to_vec())).unwrap();
                assert_eq!(got, keys);
            }
            for (code, n) in codes.iter().enumerate() {
                if code % 2 == 1 || code == 0 {
                    assert!(*n > 0, "code {code} never stored: {codes:?}");
                }
            }
        }
    }

    /// A key of up to 12 bytes of an alphabet where a byte equals the
    /// padding of [`head`], so that keys are often prefixes of others.
    fn short_key(rng: &mut rand::rngs::ChaCha8Rng) -> Vec<u8> {
        use rand::RngExt;
        let n = rng.random_range(1..=12);
        (0..n)
            .map(|_| [0, 0, 1, 0x7F, 0xFF][rng.random_range(0..5)])
            .collect()
    }

    /// The search that [`leaf_get`] replaced: every key rebuilt and
    /// compared whole, the restart points compared as byte strings.
    fn get_by_rebuilding<'a>(p: &'a [u8], key: &[u8]) -> Option<Found<'a>> {
        let v = leaf_view(p)?;
        if v.count == 0 {
            return Some(Found::Miss);
        }
        let (mut lo, mut hi) = (0, v.restarts);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let e = raw_entry(p, v.restart(p, mid)?, v.end)?;
            if e.shared != 0 {
                return None;
            }
            if &p[e.key] <= key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let g = lo.saturating_sub(1);
        let mut at = v.restart(p, g)?;
        let mut buf = Vec::new();
        for _ in g * RESTART_INTERVAL..((g + 1) * RESTART_INTERVAL).min(v.count) {
            let e = raw_entry(p, at, v.end)?;
            rebuild(keys(p), &mut buf, p, &e)?;
            match buf.as_slice().cmp(key) {
                Ordering::Less => at = e.next,
                Ordering::Equal => return Some(Found::Hit(value_of(p, e.value), e.stamps)),
                Ordering::Greater => return Some(Found::Miss),
            }
        }
        Some(Found::Miss)
    }

    /// A leaf of `keys`, ascending, whose entries store a random part of the
    /// prefix they share: the format does not ask for the longest.
    fn leaf_sharing_less(keys: &[Vec<u8>], rng: &mut rand::rngs::ChaCha8Rng) -> Vec<u8> {
        use rand::RngExt;
        let (mut body, mut restarts) = (Vec::new(), Vec::new());
        for (i, k) in keys.iter().enumerate() {
            let shared = if i % RESTART_INTERVAL == 0 {
                restarts.push((BODY + body.len()) as u16);
                0
            } else {
                rng.random_range(0..=common_prefix(&keys[i - 1], k))
            };
            put_varint(&mut body, shared as u64);
            put_varint(&mut body, (k.len() - shared) as u64);
            put_varint(&mut body, 1 << TAG_SHIFT);
            body.extend_from_slice(&k[shared..]);
            body.push(i as u8);
        }
        let mut p = vec![0u8; PAGE_SIZE];
        init_empty_leaf(&mut p, 9, Keys::Prefix);
        p[BODY..BODY + body.len()].copy_from_slice(&body);
        put_u16(&mut p, COUNT, keys.len() as u16);
        put_u16(&mut p, RESTARTS, restarts.len() as u16);
        put_u16(&mut p, DATA_END, (BODY + body.len()) as u16);
        for (i, r) in restarts.iter().enumerate() {
            put_u16(&mut p, PAGE_SIZE - 2 * (i + 1), *r);
        }
        p
    }

    lpg_test! {
        /// rmp #670: [`leaf_get`] finds what a search that rebuilds every key
        /// finds, and calls the same leaves malformed: leaves of keys that
        /// are prefixes of each other or differ in bytes of the head's
        /// padding, leaves that share less than they could, and leaves with
        /// changed bytes. The keys looked up are those of the leaf and random
        /// ones.
        fn a_leaf_search_finds_what_rebuilding_every_key_finds(ctx) {
            use rand::RngExt;
            let mut rng = ctx.stream("leaves");
            let (mut hits, mut misses, mut malformed) = (0, 0, 0);
            for trial in 0..400 {
                let n = rng.random_range(1..90);
                let long: Vec<u8> = vec![7; rng.random_range(0..200)];
                let set: std::collections::BTreeSet<Vec<u8>> = (0..n)
                    .map(|_| match trial % 3 {
                        0 => short_key(&mut rng),
                        1 => (rng.random_range(0..300u64) + (1 << 20)).to_be_bytes().to_vec(),
                        _ => [&long[..], &short_key(&mut rng)].concat(),
                    })
                    .collect();
                let keys: Vec<Vec<u8>> = set.into_iter().take(if trial % 3 == 2 { 30 } else { 90 }).collect();
                let mut p = if trial % 2 == 0 {
                    leaf_sharing_less(&keys, &mut rng)
                } else {
                    leaf_with(&keys.iter().map(Vec::as_slice).collect::<Vec<_>>())
                };
                for damage in 0..8 {
                    if damage > 0 {
                        // Mostly headers and keys: the start of the entries.
                        let end = usize::from(u16_at(&p, DATA_END));
                        let at = rng.random_range(BODY..end);
                        p[at] = [0, 1, 2, 0x7F, 0x80, 0xFF, p[at] ^ 1][rng.random_range(0..7)];
                    }
                    let mut buf = Vec::new();
                    for i in 0..40 {
                        let k = if i % 2 == 0 {
                            keys[rng.random_range(0..keys.len())].clone()
                        } else if trial % 3 == 2 {
                            [&long[..rng.random_range(0..=long.len())], &short_key(&mut rng)].concat()
                        } else {
                            short_key(&mut rng)
                        };
                        match (leaf_get(&p, &k, &mut buf), get_by_rebuilding(&p, &k)) {
                            (Some(Found::Hit(v, st)), Some(Found::Hit(w, su))) => {
                                assert_eq!((v, st), (w, su), "trial {trial}: {k:?}");
                                hits += 1;
                            }
                            (Some(Found::Miss), Some(Found::Miss)) => {
                                assert!(damage > 0 || !keys.contains(&k), "trial {trial}: {k:?}");
                                misses += 1;
                            }
                            (None, None) => malformed += 1,
                            (a, b) => panic!(
                                "trial {trial}, {k:?}: malformed {} and {}, hit {} and {}",
                                a.is_none(),
                                b.is_none(),
                                matches!(a, Some(Found::Hit(..))),
                                matches!(b, Some(Found::Hit(..)))
                            ),
                        }
                    }
                }
            }
            assert!(hits > 5000 && misses > 5000 && malformed > 500, "{hits} {misses} {malformed}");
        }
    }

    lpg_test! {
        /// rmp #670: [`inner_child`] follows the child that a comparison of
        /// whole keys follows, and calls the same pages malformed: separators
        /// shorter than the eight bytes compared first, that are prefixes of
        /// each other or end in zeros, and pages with changed bytes.
        fn an_inner_search_follows_the_child_that_whole_keys_choose(ctx) {
            use rand::RngExt;
            fn by_whole_keys(p: &[u8], key: &[u8]) -> Option<(usize, u64)> {
                let start = body_start(p)?;
                let n = count(p);
                if start + 2 * n > PAGE_SIZE {
                    return None;
                }
                let (mut lo, mut hi) = (0, n);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    if inner_cell(p, start, mid)?.0 <= key {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                if lo == 0 {
                    Some((0, u64_at(p, LEFTMOST)))
                } else {
                    Some((lo, inner_cell(p, start, lo - 1)?.1))
                }
            }
            let mut rng = ctx.stream("pages");
            let mut malformed = 0;
            // rmp #681: any bytes may be looked at.
            for _ in 0..200 {
                let mut p = vec![0u8; PAGE_SIZE];
                rng.fill(&mut p[..]);
                if rng.random_bool(0.5) {
                    put_u16(&mut p, RESTARTS, rng.random_range(0..200));
                }
                for step in 0..LOOKS {
                    std::hint::black_box(look(&p, step));
                }
            }
            for trial in 0..300 {
                let set: std::collections::BTreeSet<Vec<u8>> =
                    (0..rng.random_range(1..120)).map(|_| short_key(&mut rng)).collect();
                let keys: Vec<Vec<u8>> = set.into_iter().collect();
                let mut pv = Pivots::default();
                pv.reset(1000);
                for k in &keys {
                    // Children whose bytes would sort if they were read as key.
                    pv.push(k, rng.random());
                }
                let mut p = vec![0u8; PAGE_SIZE];
                let at = Place { tree: 9, level: 1, high_key: None, right: NONE };
                assert!(write_inner(&mut p, at, 1000, &pv, 0..keys.len()));
                // rmp #681: ascending keys, each searched from the last one's
                // child, find the children that searches of the page find.
                let mut ascending: Vec<Vec<u8>> = (0..rng.random_range(1..60))
                    .map(|_| if rng.random_bool(0.3) {
                        keys[rng.random_range(0..keys.len())].clone()
                    } else {
                        short_key(&mut rng)
                    })
                    .collect();
                ascending.sort();
                let mut slot = 0;
                for k in &ascending {
                    let found = inner_child_from(&p, k, slot);
                    assert_eq!(found, by_whole_keys(&p, k), "trial {trial}: {k:?} from {slot}");
                    slot = found.unwrap().0;
                }
                for damage in 0..6 {
                    if damage > 0 {
                        // A slot or a cell.
                        let at = if rng.random_bool(0.5) {
                            BODY + rng.random_range(0..2 * keys.len())
                        } else {
                            let cell = usize::from(u16_at(&p, BODY + 2 * rng.random_range(0..keys.len())));
                            cell.min(PAGE_SIZE - 4) + rng.random_range(0..4)
                        };
                        p[at] = rng.random();
                    }
                    for i in 0..40 {
                        let k = if i % 2 == 0 {
                            keys[rng.random_range(0..keys.len())].clone()
                        } else {
                            short_key(&mut rng)
                        };
                        let got = inner_child(&p, &k);
                        assert_eq!(got, by_whole_keys(&p, &k), "trial {trial}: {k:?}");
                        malformed += usize::from(got.is_none());
                        if damage == 0 {
                            assert_eq!(got.unwrap().0, keys.partition_point(|x| *x <= k));
                        }
                    }
                }
            }
            assert!(malformed > 100, "{malformed}");
        }
    }

    lpg_test! {
        /// A leaf whose page checksum is valid can still hold any bytes: an
        /// entry header whose shared and unshared lengths overflow when added
        /// decodes as malformed, never panics, in both key forms. Seeded
        /// leaves get such a header at a random entry; each decoder then
        /// reports a malformed leaf or returns, and the header itself decodes
        /// to `None` (rmp #32 audit: `raw_entry` added them unchecked).
        fn an_entry_header_whose_lengths_overflow_decodes_as_malformed(ctx) {
            use rand::RngExt;
            let seed = ctx.seed_text();
            let mut rng = ctx.stream("leaves");
            let mut malformed = 0;
            for trial in 0..200 {
                let mode = if trial % 2 == 0 {
                    Keys::Fields
                } else {
                    Keys::Prefix
                };
                let keys = adj_set(&mut rng, 2 + trial % 60, trial % 3 == 0, false);
                let mut es = Entries::default();
                es.set_keys(mode);
                for k in &keys {
                    es.push(k, Value::Inline(b"v"));
                }
                let mut p = vec![0u8; PAGE_SIZE];
                let at = Place {
                    tree: 9,
                    level: 0,
                    high_key: None,
                    right: NONE,
                };
                assert!(write_leaf(
                    &mut p,
                    at,
                    &es,
                    0..es.len(),
                    &mut Encoder::default()
                ));
                let v = leaf_view(&p).unwrap();
                let mut starts = Vec::new();
                let mut o = v.start;
                for _ in 0..v.count {
                    starts.push(o);
                    o = raw_entry(&p, o, v.end).unwrap().next;
                }
                let o = starts[rng.random_range(0..starts.len())];
                // Lengths whose sum exceeds `usize::MAX`.
                let shared = u64::MAX - rng.random_range(0..1 << 20);
                let unshared = rng.random_range(1 << 21..=u64::MAX);
                let mut header = Vec::new();
                put_varint(&mut header, shared);
                put_varint(&mut header, unshared);
                header.push(0);
                if o + header.len() > v.end {
                    continue;
                }
                p[o..o + header.len()].copy_from_slice(&header);
                assert!(
                    raw_entry(&p, o, v.end).is_none(),
                    "seed {seed} trial {trial}"
                );
                let mut buf = Vec::new();
                let mut none = leaf_entries(&p, |_, _| {}).is_err();
                none |= leaf_decode(&p, 0, &mut Entries::default()).is_none();
                for k in [&keys[0], &keys[keys.len() - 1]] {
                    none |= leaf_get(&p, k, &mut buf).is_none();
                    none |= leaf_for_each_from(&p, k, &mut buf, |_, _, _| true).is_none();
                }
                malformed += usize::from(none);
            }
            assert!(
                malformed > 150,
                "seed {seed}: {malformed} leaves reported malformed"
            );
        }
    }

    lpg_test! {
        /// [`leaf_apply`] writes the same bytes as decoding and re-encoding the
        /// tail in field-delta leaves too, and the keys stay the model's:
        /// random puts, deletes and delete stamps of seeded adjacency keys,
        /// some of a shape stored whole, until leaves are full.
        fn apply_matches_the_full_reencode_in_field_delta_leaves(ctx) {
            use rand::RngExt;
            let seed = ctx.seed_text();
            let mut rng = ctx.stream("leaves");
            let (mut full, mut shifted) = (0, 0);
            // 3 trials: over seeds 1-5 they give 232-415 puts that do not fit
            // and 2 623-2 792 moved boundaries (60 trials gave about 20 times
            // as many), above the thresholds asserted below.
            for trial in 0..3 {
                let mut p = vec![0u8; PAGE_SIZE];
                let mut es = Entries::default();
                es.set_keys(Keys::Fields);
                let at = Place {
                    tree: 9,
                    level: 0,
                    high_key: None,
                    right: NONE,
                };
                assert!(write_leaf(&mut p, at, &es, 0..0, &mut Encoder::default()));
                let mut model = std::collections::BTreeMap::<Vec<u8>, Stamps>::new();
                for _ in 0..1500 {
                    let mut key = adj([
                        rng.random_range(0..4),
                        rng.random_range(0..2),
                        [1, 2, 1 << 40][rng.random_range(0..3)],
                        rng.random_range(0..60),
                        rng.random_range(0..2000),
                    ]);
                    if rng.random_range(0..50) == 0 {
                        key[8] = 2;
                    }
                    let kind = if model.is_empty() {
                        0
                    } else {
                        [0, 0, 0, 1, 2][rng.random_range(0..5)]
                    };
                    if kind > 0 && rng.random_range(0..4) > 0 {
                        let n = rng.random_range(0..model.len());
                        key = model.keys().nth(n).unwrap().clone();
                    }
                    let stamps = Stamps::new(rng.random_range(0..1 << 30), 0);
                    let restamp = rng.random_range(1..1 << 30);
                    let change = match kind {
                        0 => Change::Put(Value::Inline(&[]), stamps),
                        1 => Change::Delete,
                        _ => Change::Restamp(restamp),
                    };
                    let pos = model.range::<Vec<u8>, _>(..&key).count();
                    let (r, after) = apply_both(&p, &key, change);
                    match (r, kind) {
                        (Some(Applied::Done(_)), 0) => {
                            if model.insert(key, stamps).is_none() {
                                shifted += usize::from(model.len() - pos > RESTART_INTERVAL);
                            }
                        }
                        (Some(Applied::Done(_)), 1) => {
                            model.remove(&key);
                            shifted += usize::from(model.len() - pos >= RESTART_INTERVAL);
                        }
                        (Some(Applied::Done(_)), _) => {
                            model.get_mut(&key).unwrap().deleted = restamp;
                        }
                        (Some(Applied::NotFound), k) => assert!(k > 0 && !model.contains_key(&key)),
                        // A put that does not fit, or a delete or delete stamp
                        // that grows the leaf (moved restart points).
                        (Some(Applied::Full), _) => full += 1,
                        other => panic!("seed {seed} trial {trial}: {other:?}"),
                    }
                    p = after;
                }
                let mut got = Vec::new();
                leaf_entries(&p, |_, e| got.push((e.key.to_vec(), e.stamps))).unwrap();
                assert_eq!(got, model.into_iter().collect::<Vec<_>>(), "seed {seed}");
            }
            assert!(full > 20, "{full} puts did not fit");
            assert!(shifted > 1000, "{shifted} changes moved a boundary");
        }
    }
}
