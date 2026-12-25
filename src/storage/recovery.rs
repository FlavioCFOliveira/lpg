//! Recovery at open: TS-13 steps 4, 5 and 6, in two passes. Step 7 is the
//! engine's: it starts with an empty old-version store
//! ([`crate::tx::mvcc::Mvcc`]); loading the statistics comes with them
//! (rmp #32). Step 8 (the open checkpoint) runs in [`super::engine`].
//!
//! - **Step 4** ([`scan`]). The segments of the generation must name the
//!   database of `CONTROL` ([`wal::check_database`]) and are checked
//!   against the redo point R: the segment holding R exists unless the log
//!   is empty after a clean shutdown; segments from there on form one
//!   chain; and the last frame position of the newest segment holds no
//!   valid frame, since the writer creates the next segment before it
//!   writes that frame (TS-09). A missing segment is corruption
//!   (FR-REC-008), as InnoDB refuses a broken chain of redo files (R-INNO
//!   `log/log0files_finder.cc:121-163, 350-355`).
//! - **Pass 1, step 5** ([`scan`]). From R, groups are validated frame by
//!   frame, holding one frame, and the counters of each valid group's
//!   `COMMIT` record are taken. Where the next group at X is not valid, the
//!   rest of the WAL is searched for a later valid group whose first LSN is
//!   above X and whose salt is at least the last valid group's. If one
//!   exists the WAL is corrupt; otherwise the group at X is a torn tail and
//!   the WAL ends at X, the WAL end E.
//! - **Pass 2, step 6** ([`redo`]). The records from R to E are parsed and
//!   each page record is redone through the buffer pool: an `FPI` restores
//!   its page without reading it, so a torn page is replaced before
//!   anything reads it (TS-10); any other page record applies only if the
//!   page's LSN is below the record's end LSN, PostgreSQL's page rule (R-PG
//!   @ `71e406c` `src/backend/access/transam/xlogutils.c:450-453`). Every
//!   record up to E is durable, so the pool evicts as it needs. The image
//!   of page 0 takes the database UUID of `CONTROL`, since a log that a
//!   restore copied holds the UUID of the source (rmp #528). Memory: the
//!   pool, one frame and one record buffer, charged to the accountant.
//!   The counters are the maximum of `CONTROL` and the valid groups'
//!   `COMMIT` records. The `STATS_DELTA` records change no page: they are
//!   collected for open's statistics ([`crate::catalog::stats::Replay`],
//!   TS-17), which no recount replaces. The logical records of a large
//!   commit (`L_PUT`, `L_DEL`, `L_TREE`) change no page; a large commit
//!   whose `L_DONE` the WAL does not hold is returned ([`LargeCommit`]) and
//!   re-applied from them after redo ([`crate::tx::commit::reapply`],
//!   TS-16 Large path).

use std::collections::BTreeMap;
use std::path::Path;

use super::Storage;
use super::StorageFile;
use super::btree::redo::{self, Scratch};
use super::control::Control;
use super::datafile::{self, Datafile, MAX_PAGES};
use super::error::{Error, Result};
use super::page;
use super::pool::Pool;
use super::wal::record::{self, HEADER, MAX_RECORD, Record};
use super::wal::{
    self, Counters, FRAME_BYTES, FRAME_HEADER, FRAME_SIZE, KIND_COMMIT, KIND_RECORDS, PAYLOAD,
    SEGMENT_FRAMES, SEGMENT_SPAN,
};

/// What pass 1 found.
pub(crate) struct Scanned {
    /// The redo point R.
    pub(crate) redo_point: u64,
    /// The WAL end E: where the next group starts.
    pub(crate) wal_end: u64,
    /// The counters (step 6).
    pub(crate) counters: Counters,
    /// Whether the log was empty: no segment holds the redo point.
    pub(crate) empty_log: bool,
    /// Valid groups from R to E.
    pub(crate) groups: u64,
    /// WAL bytes from the redo point to the WAL end.
    pub(crate) bytes: u64,
    /// The segment files of the generation, by first LSN.
    pub(crate) segments: BTreeMap<u64, Box<dyn StorageFile>>,
}

/// A valid group read from the WAL.
struct Group {
    salt: u64,
    counters: Counters,
    /// LSN after its commit frame.
    end: u64,
}

/// Reads frames by LSN from the chain of segments.
struct Reader<'a> {
    segments: &'a BTreeMap<u64, Box<dyn StorageFile>>,
    /// End of the frame stream: the end of the newest segment.
    end: u64,
}

impl Reader<'_> {
    /// Reads the frame at `lsn` into `buf` and returns its header if it is
    /// valid there.
    fn frame(&self, lsn: u64, buf: &mut [u8]) -> Result<Option<wal::FrameHead>> {
        let Some((&first, file)) = self.segments.range(..=lsn).next_back() else {
            return Ok(None);
        };
        if lsn + FRAME_BYTES > first + SEGMENT_SPAN {
            return Ok(None);
        }
        let n = file.read_at(buf, lsn - first)?;
        if n < FRAME_SIZE {
            return Ok(None);
        }
        Ok(wal::decode_frame(buf, lsn))
    }

    /// The valid group starting at `x` whose salt is at least `min_salt`,
    /// or `None` (TS-09 Valid group). Holds one frame, in `buf`.
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] for a valid commit frame without a `COMMIT`
    /// record at its record offset; [`Error::Io`].
    fn group(&self, x: u64, min_salt: u64, buf: &mut [u8]) -> Result<Option<Group>> {
        let mut lsn = x;
        let mut salt = None;
        let mut mixed = false;
        loop {
            if lsn + FRAME_BYTES > self.end {
                return Ok(None);
            }
            let Some(h) = self.frame(lsn, buf)? else {
                return Ok(None);
            };
            mixed |= salt.is_some_and(|s| s != h.salt);
            salt.get_or_insert(h.salt);
            match h.kind {
                KIND_RECORDS => lsn += FRAME_BYTES,
                KIND_COMMIT => {
                    if h.first_lsn != x || h.salt < min_salt || mixed {
                        return Ok(None);
                    }
                    let r = wal::commit_record(buf, &h).ok_or_else(|| {
                        Error::Corruption(format!(
                            "WAL commit frame at LSN {lsn:#x} holds no COMMIT record"
                        ))
                    })?;
                    return Ok(Some(Group {
                        salt: h.salt,
                        counters: r.counters,
                        end: lsn + FRAME_BYTES,
                    }));
                }
                _ => return Ok(None),
            }
        }
    }

    /// Step 5: whether a valid group with first LSN above `x` and salt at
    /// least `min_salt` exists anywhere after `x`.
    fn later_valid_group(&self, x: u64, min_salt: u64, buf: &mut [u8]) -> Result<Option<u64>> {
        let mut q = x + FRAME_BYTES;
        while q + FRAME_BYTES <= self.end {
            if let Some(h) = self.frame(q, buf)?
                && h.kind == KIND_COMMIT
                && h.salt >= min_salt
            {
                let first = h.first_lsn;
                if first > x && first <= q && self.group(first, min_salt, buf)?.is_some() {
                    return Ok(Some(first));
                }
            }
            q += FRAME_BYTES;
        }
        Ok(None)
    }
}

/// Runs TS-13 step 4 and pass 1 (step 5) for generation `generation` at
/// `location`, from `control`'s redo point. Writes nothing.
///
/// # Errors
///
/// [`Error::Corruption`] for a missing segment, one of a wrong length or
/// one of another database (step 4) or a corrupt WAL (step 5); [`Error::Io`].
pub(crate) fn scan(
    storage: &dyn Storage,
    location: &Path,
    generation: u64,
    control: &Control,
) -> Result<Scanned> {
    let r = control.redo_point;
    let mut segments: BTreeMap<u64, Box<dyn StorageFile>> = BTreeMap::new();
    for name in storage.list(location)? {
        if let Some((g, lsn)) = wal::parse_segment_name(&name)
            && g == generation
        {
            let file = storage.open(&location.join(&name))?;
            // A segment gets its name only once it is whole and synced
            // (`Wal::create_segment`), so a crash never leaves another
            // length: commits after a cut would be lost without a word, as
            // a cut segment reads like the end of the log (rmp #389).
            let len = file.len()?;
            if len != wal::SEGMENT_SIZE {
                return Err(Error::Corruption(format!(
                    "WAL segment {} is {len} bytes long instead of {}",
                    wal::segment_name(generation, lsn),
                    wal::SEGMENT_SIZE
                )));
            }
            wal::check_database(&*file, &wal::segment_name(generation, lsn), &control.uuid)?;
            segments.insert(lsn, file);
        }
    }
    let base = Counters {
        commit_ts: control.commit_ts,
        next_element_id: control.next_element_id,
        next_catalog_id: control.next_catalog_id,
        next_token_id: control.next_token_id,
    };
    // Step 4: the segment holding R.
    let holders: Vec<u64> = segments
        .keys()
        .copied()
        .filter(|&f| f <= r && r < f + SEGMENT_SPAN)
        .collect();
    let holder = match holders[..] {
        [] => {
            if control.clean_shutdown && segments.keys().all(|&f| f <= r) {
                return Ok(Scanned {
                    redo_point: r,
                    wal_end: r,
                    counters: base,
                    empty_log: true,
                    groups: 0,
                    bytes: 0,
                    segments,
                });
            }
            return Err(Error::Corruption(format!(
                "no WAL segment of generation {generation} holds the redo point {r:#x}"
            )));
        }
        [h] => h,
        _ => {
            return Err(Error::Corruption(format!(
                "WAL segments {holders:x?} overlap at the redo point {r:#x}"
            )));
        }
    };
    let mut expected = holder;
    for &f in segments.range(holder..).map(|(f, _)| f) {
        if f != expected {
            return Err(Error::Corruption(format!(
                "WAL segment {} is missing",
                wal::segment_name(generation, expected)
            )));
        }
        expected = f + SEGMENT_SPAN;
    }
    let newest = expected - SEGMENT_SPAN;
    let reader = Reader {
        segments: &segments,
        end: expected,
    };
    let mut buf = vec![0u8; FRAME_SIZE];
    let last = newest + (SEGMENT_FRAMES - 1) * FRAME_BYTES;
    if reader.frame(last, &mut buf)?.is_some() {
        return Err(Error::Corruption(format!(
            "WAL segment {} is missing: the last frame of the newest segment is valid",
            wal::segment_name(generation, expected)
        )));
    }
    // Pass 1.
    let mut x = r;
    let mut counters = base;
    let mut last_salt = None;
    let mut groups = 0;
    while let Some(g) = reader.group(x, last_salt.unwrap_or(0), &mut buf)? {
        counters = counters.max(g.counters);
        last_salt = Some(g.salt);
        groups += 1;
        x = g.end;
    }
    // Step 5.
    if let Some(first) = reader.later_valid_group(x, last_salt.unwrap_or(0), &mut buf)? {
        return Err(Error::Corruption(format!(
            "WAL corrupt: the group at LSN {x:#x} is not valid, but a later group at \
             LSN {first:#x} is"
        )));
    }
    Ok(Scanned {
        redo_point: r,
        wal_end: x,
        counters,
        empty_log: false,
        groups,
        bytes: x - r,
        segments,
    })
}

/// The record stream of the valid groups from R to E, read one frame at a
/// time.
struct Stream<'a> {
    reader: Reader<'a>,
    /// The frame loaded in `frame`, or `u64::MAX`.
    loaded: u64,
    frame: Vec<u8>,
    head: wal::FrameHead,
}

impl Stream<'_> {
    /// Loads the frame at `lsn`, which pass 1 found valid.
    fn load(&mut self, lsn: u64) -> Result<()> {
        if self.loaded != lsn {
            self.head = self.reader.frame(lsn, &mut self.frame)?.ok_or_else(|| {
                Error::Corruption(format!("WAL frame at LSN {lsn:#x} changed during recovery"))
            })?;
            self.loaded = lsn;
        }
        Ok(())
    }

    fn payload(&self) -> &[u8] {
        &self.frame[FRAME_HEADER..]
    }
}

/// A large commit found by redo without its `L_DONE` (TS-13, TS-16 Large
/// path): its group's logical records are re-applied after redo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LargeCommit {
    /// LSN of the group's first frame, where its logical records start.
    pub(crate) start: u64,
    /// LSN of the group's commit frame.
    pub(crate) commit: u64,
    /// Its commit timestamp.
    pub(crate) ts: u64,
}

/// What [`walk`] passes on.
enum Event<'a> {
    /// A record, decoded, and its end LSN.
    Record(&'a Record<'a>, u64),
    /// The `COMMIT` record of a group whose commit frame is at LSN `lsn`.
    Commit(Record<'a>, u64),
}

/// Reads the record stream of the valid groups from `from` to `to`, one
/// frame and one record at a time, and passes each record and each group's
/// `COMMIT` record to `f`.
fn walk(
    reader: Reader<'_>,
    from: u64,
    to: u64,
    mut f: impl FnMut(Event<'_>) -> Result<()>,
) -> Result<()> {
    let mut s = Stream {
        reader,
        loaded: u64::MAX,
        frame: vec![0u8; FRAME_SIZE],
        head: wal::FrameHead {
            kind: 0,
            salt: 0,
            commit_at: 0,
            first_lsn: 0,
        },
    };
    let mut rec = Vec::with_capacity(MAX_RECORD);
    // `lsn` is the frame being read, `off` the position in its payload.
    let mut lsn = from;
    let mut off = 0;
    while lsn < to {
        s.load(lsn)?;
        if s.head.kind == KIND_COMMIT && off >= s.head.commit_at {
            if off != s.head.commit_at {
                return Err(corrupt(lsn, "a record runs into the COMMIT record"));
            }
            let at = FRAME_HEADER + s.head.commit_at;
            let c = record::decode(&s.frame[at..at + record::COMMIT_LEN])
                .ok_or_else(|| corrupt(lsn, "a malformed COMMIT record"))?;
            f(Event::Commit(c, lsn))?;
            // The group ends; the next starts at the next frame.
            lsn += FRAME_BYTES;
            off = 0;
            continue;
        }
        if off + HEADER > PAYLOAD {
            lsn += FRAME_BYTES;
            off = 0;
            continue;
        }
        let len = record::declared_len(&s.payload()[off..]);
        if len == 0 {
            lsn += FRAME_BYTES;
            off = 0;
            continue;
        }
        if !(HEADER..=MAX_RECORD).contains(&len) {
            return Err(corrupt(lsn, &format!("a record declares {len} bytes")));
        }
        rec.clear();
        let mut end = 0;
        while rec.len() < len {
            s.load(lsn)?;
            let limit = if s.head.kind == KIND_COMMIT {
                s.head.commit_at
            } else {
                PAYLOAD
            };
            let n = (len - rec.len()).min(limit.saturating_sub(off));
            if n == 0 {
                return Err(corrupt(lsn, "a record runs past its group"));
            }
            rec.extend_from_slice(&s.payload()[off..off + n]);
            off += n;
            end = lsn + (FRAME_HEADER + off) as u64;
            if off == PAYLOAD {
                lsn += FRAME_BYTES;
                off = 0;
            }
        }
        let r = record::decode(&rec).ok_or_else(|| corrupt(lsn, "a malformed record"))?;
        f(Event::Record(&r, end))?;
    }
    Ok(())
}

/// Runs pass 2 (TS-13 step 6): redoes every page record from R to E,
/// which [`scan`] found, through `pool`, extending `data` where an `FPI`
/// names a page beyond its end and writing the database UUID `uuid` into
/// each image of page 0, and adds every `STATS_DELTA` record to
/// `stats`, in WAL order. A large commit whose `L_DONE` the WAL does not
/// hold is put in `large` (TS-16 Large path). Returns the page records
/// applied.
///
/// # Errors
///
/// [`Error::Corruption`] for a malformed record, a page number beyond the
/// largest data file, or a record that does not apply to its page;
/// errors of [`crate::catalog::stats::Replay::add`];
/// [`Error::MemoryLimit`] if the frame and record buffers do not fit the
/// cap; ENOSPC if the data file cannot be extended; errors of the pool.
pub(crate) fn redo(
    scanned: &Scanned,
    pool: &Pool,
    data: &Datafile,
    uuid: &[u8; 16],
    stats: &mut crate::catalog::stats::Replay,
    large: &mut Option<LargeCommit>,
) -> Result<u64> {
    if scanned.wal_end == scanned.redo_point {
        return Ok(0);
    }
    let _buffers = pool.reserve((FRAME_SIZE + MAX_RECORD) as u64)?;
    let reader = Reader {
        segments: &scanned.segments,
        end: u64::MAX,
    };
    let mut scratch = Scratch::default();
    let mut applied = 0;
    walk(reader, scanned.redo_point, scanned.wal_end, |ev| match ev {
        Event::Commit(
            Record::Commit {
                counters, flags, ..
            },
            lsn,
        ) => {
            if flags & record::COMMIT_LARGE != 0 {
                // The large commit's group starts at the commit frame's
                // recorded first LSN, read with the frame.
                *large = Some(LargeCommit {
                    start: 0,
                    commit: lsn,
                    ts: counters.commit_ts,
                });
            }
            Ok(())
        }
        Event::Commit(..) => Ok(()),
        Event::Record(Record::StatsDelta { saved, ts, items }, _) => stats.add(*saved, *ts, items),
        Event::Record(Record::LDone { ts }, _) => {
            if large.is_some_and(|l| l.ts == *ts) {
                *large = None;
            }
            Ok(())
        }
        Event::Record(r, end) => {
            if apply(r, end, pool, data, uuid, &mut scratch)? {
                applied += 1;
            }
            Ok(())
        }
    })?;
    if let Some(l) = large.as_mut() {
        // The first LSN of the large commit's group, from its commit frame.
        let mut buf = vec![0u8; FRAME_SIZE];
        let head = Reader {
            segments: &scanned.segments,
            end: u64::MAX,
        }
        .frame(l.commit, &mut buf)?
        .ok_or_else(|| corrupt(l.commit, "a large commit's frame changed during recovery"))?;
        l.start = head.first_lsn;
    }
    Ok(applied)
}

/// Removes from `pages` every page of which the WAL from `from` to `to`,
/// two group ends of the open database's log, holds a full-page image.
///
/// # Errors
///
/// As [`redo`]; [`Error::Io`] opening a segment.
pub(crate) fn drop_imaged(
    core: &super::engine::Core,
    from: u64,
    to: u64,
    pages: &mut std::collections::BTreeSet<u64>,
) -> Result<()> {
    let segments = open_segments(core, from, to)?;
    let _buffers = core.pool.reserve((FRAME_SIZE + MAX_RECORD) as u64)?;
    let reader = Reader {
        segments: &segments,
        end: u64::MAX,
    };
    walk(reader, from, to, |ev| {
        if let Event::Record(Record::Fpi { page, .. }, _) = ev {
            pages.remove(page);
        }
        Ok(())
    })
}

/// The segments of the open database that hold an LSN in `from..to`,
/// opened for reading, by first LSN.
fn open_segments(
    core: &super::engine::Core,
    from: u64,
    to: u64,
) -> Result<BTreeMap<u64, Box<dyn StorageFile>>> {
    let mut segments = BTreeMap::new();
    for first in core.wal.segment_lsns() {
        if first + SEGMENT_SPAN > from && first < to {
            segments.insert(first, core.storage.open(&core.wal.segment_path(first))?);
        }
    }
    Ok(segments)
}

/// The logical records of the large commit `l` (TS-16 Large path), in log
/// order, read from the WAL segments of `core`'s generation: each `L_TREE`
/// as `Logical::Tree`, each `L_DEL` and each `L_PUT` whose parts are
/// complete as `Logical::Op`. A put's value is held whole (it was held
/// whole in the committing transaction's write set).
///
/// # Errors
///
/// As [`redo`]; [`Error::Io`] opening a segment.
pub(crate) fn logical_records(
    core: &super::engine::Core,
    l: LargeCommit,
    mut f: impl FnMut(Logical<'_>) -> Result<()>,
) -> Result<()> {
    let segments = open_segments(core, l.start, l.commit + FRAME_BYTES)?;
    let _buffers = core.pool.reserve((FRAME_SIZE + MAX_RECORD) as u64)?;
    let reader = Reader {
        segments: &segments,
        end: u64::MAX,
    };
    let mut value: Vec<u8> = Vec::new();
    walk(reader, l.start, l.commit + FRAME_BYTES, |ev| match ev {
        Event::Record(Record::LTree { id, keys }, _) => f(Logical::Tree {
            id: *id,
            keys: *keys,
        }),
        Event::Record(
            Record::Logical {
                tree,
                stamp,
                put,
                key,
                total,
                offset,
                part,
            },
            _,
        ) => {
            if !put {
                return f(Logical::Op {
                    tree: *tree,
                    key,
                    value: None,
                    stamp: *stamp,
                });
            }
            if *offset == 0 {
                value.clear();
            }
            if value.len() as u64 != u64::from(*offset) {
                return Err(Error::Corruption(
                    "a large commit's value part out of order".into(),
                ));
            }
            value.extend_from_slice(part);
            if value.len() as u64 == u64::from(*total) {
                return f(Logical::Op {
                    tree: *tree,
                    key,
                    value: Some(&value),
                    stamp: *stamp,
                });
            }
            Ok(())
        }
        _ => Ok(()),
    })
}

/// A logical record of a large commit ([`logical_records`]).
pub(crate) enum Logical<'a> {
    /// A tree it creates.
    Tree {
        /// The identifier.
        id: u64,
        /// The key kind: 0 prefix, 1 fields.
        keys: u8,
    },
    /// A put (`value` `Some`) or a delete of `key` in `tree`, with `stamp`.
    Op {
        /// The tree.
        tree: u64,
        /// The key.
        key: &'a [u8],
        /// The whole value of a put.
        value: Option<&'a [u8]>,
        /// 0 or the commit timestamp.
        stamp: u64,
    },
}

fn corrupt(lsn: u64, what: &str) -> Error {
    Error::Corruption(format!("WAL frame at LSN {lsn:#x}: {what}"))
}

/// Redoes the record `r`, which ends at LSN `end`, through `pool`, by the
/// page rule; returns whether it changed a page.
fn apply(
    r: &Record<'_>,
    end: u64,
    pool: &Pool,
    data: &Datafile,
    uuid: &[u8; 16],
    s: &mut Scratch,
) -> Result<bool> {
    let Some(p) = r.page() else {
        return match r {
            Record::Logical { .. } | Record::LTree { .. } | Record::LDone { .. } => Ok(false),
            _ => Err(Error::Corruption(format!(
                "a COMMIT record before the end of its group, ending at {end:#x}"
            ))),
        };
    };
    // A valid record can still name a page no data file can hold: damage
    // that its frame's CRC-32C does not cover, or a frame written by
    // something else. SQLite rejects a frame with an impossible page number
    // before using it (R-SQLITE `src/wal.c:1053-1056`, page 0); lpg logs
    // page 0, so the bound is the file's size limit.
    if p >= MAX_PAGES {
        return Err(Error::Corruption(format!(
            "WAL record ending at {end:#x} names page {p}, beyond the largest data file"
        )));
    }
    let pin = if matches!(r, Record::Fpi { .. }) {
        // `used` is 0 before the header is read, so this reserves through
        // `p` (TS-05 extension, TS-13 step 6).
        data.ensure(p + 1)?;
        pool.create(p, end)?
    } else {
        if p >= data.reserved_pages() {
            return Err(Error::Corruption(format!(
                "WAL record ending at {end:#x} changes page {p}, beyond the data file"
            )));
        }
        let pin = pool.fetch(p)?;
        if page::lsn(&pin.read()?) >= end {
            return Ok(false);
        }
        pin
    };
    let mut g = pin.write()?;
    redo::redo(&mut g, r, end, s).map_err(|what| {
        Error::Corruption(format!(
            "WAL record ending at {end:#x} does not redo on page {p}: {what}"
        ))
    })?;
    if p == 0 && matches!(r, Record::Fpi { .. }) {
        // Under the same latch, so that no image with another UUID reaches
        // the data file.
        datafile::set_database(&mut g, uuid);
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
