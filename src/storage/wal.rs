//! The write-ahead log (TS-09): frames, the record stream, segments, the
//! open group and the writer thread `lpg-wal`.
//!
//! **Frames.** Every frame is [`FRAME_SIZE`] bytes: a [`FRAME_HEADER`]-byte
//! header and an 8 KiB payload. Integers are little-endian.
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 4 | CRC-32C of bytes 4..[`FRAME_SIZE`] |
//! | 4 | 1 | kind: 1 records, 2 commit (the last frame of a group) |
//! | 5 | 2 | commit frame: offset of the `COMMIT` record in the payload; else 0 |
//! | 7 | 1 | zero |
//! | 8 | 8 | LSN: the frame's position in the frame stream |
//! | 16 | 8 | salt of the open that wrote the frame |
//! | 24 | 8 | commit frame: LSN of the group's first frame; else 0 |
//! | 32 | 8192 | payload: the group's record stream ([`record`]) |
//!
//! A frame is valid when its CRC-32C matches, its kind is known, a commit
//! frame's record offset leaves room for the `COMMIT` record, and its LSN
//! equals its position. A group is valid when its commit frame is valid,
//! records the group's start as its first LSN, every frame from the start
//! is valid and carries the commit frame's salt, and the salt is at least
//! the salt of the group before it (TS-09).
//!
//! **Record stream.** The payloads of a group's frames, in order, form one
//! byte stream of records ([`record`]); a record may span frames. The
//! stream ends with the `COMMIT` record, in the last frame, whose rest is
//! zero. The page LSN a record gives its page is the LSN just after the
//! record's last byte (its end LSN). PostgreSQL's records continue across
//! WAL pages the same way (`xlp_rem_len`, R-PG @ `71e406c`
//! `src/include/access/xlog_internal.h:46-50, 75`), and its `XLogInsert`
//! returns the end of the record as the page LSN
//! (`src/backend/access/transam/xloginsert.c:474-477`).
//!
//! **Segments.** Files `wal-<g>-<lsn>` of [`SEGMENT_SIZE`] bytes, each
//! holding [`SEGMENT_FRAMES`] frames, then the [`TRAILER`] bytes that name
//! the database, which are not part of the stream:
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | [`SEGMENT_SPAN`] | 4 | CRC-32C of the 24 bytes after it |
//! | + 4 | 8 | magic `LPGWALS\0` |
//! | + 12 | 16 | database UUID, as in `CONTROL` |
//! | + 28 | 228 | zero |
//!
//! The trailer is written once, when the segment is created, and stays when
//! the segment is recycled. A restore creates the segments of the copy, with
//! the UUID of the copy (rmp #528). Without the trailer, recovery would
//! replay the log of another database whose positions and salts, which are
//! small counters, fit (rmp #489). PostgreSQL writes the system identifier
//! into the header of each segment and checks it as it reads (R-PG @
//! `9d8a5ab` `src/backend/access/transam/xlogreader.c:1384-1391`). A segment
//! exists before any group writes into it or ends in it, and it is made
//! durable (`sync_data`, then `sync_dir`) before it is used (TS-09 creation order).
//!
//! **Group commit.** A committer, under the commit latch, appends the
//! records of its changes to the open group's buffer, a fixed number of
//! frames reserved at open ([`group_buffer_frames`]). When the buffer
//! would overflow, the committer writes the completed frames to their
//! segment positions once the previous group is durable, without a sync
//! ([`Wal::make_room`]). The writer thread takes the commit latch only to
//! swap the open group for an empty one, then appends the `COMMIT` record,
//! fills the frame headers, writes the rest of the group with one
//! `write_at` per segment it touches, and calls `sync_data` on every
//! segment the group touched. Only then does it advance the durable LSN and
//! wake the committers of the group. Group k+1 is therefore written only
//! after the `sync_data` of group k has returned. While the writer syncs
//! one group, later committers join the next: the batching of PostgreSQL's
//! `XLogFlush` (R-PG `src/backend/access/transam/xlog.c:2893-2899`) and of
//! InnoDB's log writer and flusher threads (R-INNO `log/log0write.cc`,
//! "Background redo log threads"). A checkpoint closes and writes the open
//! group itself, under the commit latch ([`Wal::write_open_group`], TS-11
//! step 1).
//!
//! **Gather window** (task #15). The committers a durable group wakes
//! rejoin only after the writer has closed the next group, so without a
//! window each of them waits for two flushes (laboratory report, #15 "Open
//! point 1"). Before it closes a group, the writer therefore waits until as
//! many commits have joined it as were active around the previous group
//! (that group's commits plus those that joined while it was written), for
//! at most half the duration of the previous group's write and sync. It
//! does not wait when that number is below 2, so a lone committer pays
//! nothing. This is PostgreSQL's `commit_delay`, a sleep before the flush
//! taken only when at least `commit_siblings` other transactions are active
//! (R-PG `src/backend/access/transam/xlog.c:2954-2966`), with the delay set
//! to half a flush, the starting value its documentation recommends (R-PG
//! `doc/src/sgml/wal.sgml:946-950`), and ended early once the expected
//! commits have joined.
//!
//! **Segment creation** (task #15, D4). Creating a segment zero-fills 16 MiB
//! and syncs it (18-40 ms measured). It holds only the creation latch, not
//! the segment map that the writer and committers read, so a committer
//! waits only for a segment it needs. The creation ahead of use runs on the
//! checkpointer thread when the writer asks for it, not on the writer
//! thread: PostgreSQL's checkpointer preallocates segments (`PreallocXlogFiles`,
//! R-PG `src/backend/access/transam/xlog.c:3802-3824`, called at `8208`),
//! fills the temporary file without a lock and takes `ControlFileLock` only
//! to install it (`InstallXLogFileSegment`, `xlog.c:3675-3700`).

use crate::sync::atomic::{AtomicU64, Ordering};
use crate::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::error::{Error, Health, Result, is_no_space};
use super::page::PAGE_SIZE;
use super::{Storage, StorageFile};
use crate::obs::MetricsSink;
use crate::obs::names::transaction_log::{
    APPEND_BATCH_SIZE, APPENDED_BYTES, FLUSHES, FRAMES, GROUPS, SEGMENTS_CREATED, SIZE,
};

pub(crate) mod record;

use record::{COMMIT_LEN, Encoded};

/// Bytes of a frame header.
pub(crate) const FRAME_HEADER: usize = 32;
/// Bytes of one frame: header and payload.
pub(crate) const FRAME_SIZE: usize = FRAME_HEADER + PAYLOAD;
/// [`FRAME_SIZE`] as `u64`, for LSN arithmetic.
pub(crate) const FRAME_BYTES: u64 = FRAME_SIZE as u64;
/// Bytes of a frame's payload: record-stream bytes per frame.
pub(crate) const PAYLOAD: usize = PAGE_SIZE;
/// [`PAYLOAD`] as `u64`.
const PAYLOAD_BYTES: u64 = PAYLOAD as u64;
/// Bytes of a segment file (TS-09).
pub(crate) const SEGMENT_SIZE: u64 = 16 << 20;
/// Frames in one segment: ⌊16 MiB / frame size⌋.
pub(crate) const SEGMENT_FRAMES: u64 = SEGMENT_SIZE / FRAME_BYTES;
/// LSNs one segment holds.
pub(crate) const SEGMENT_SPAN: u64 = SEGMENT_FRAMES * FRAME_BYTES;
/// Bytes of the fields of a segment's trailer, at offset [`SEGMENT_SPAN`].
pub(crate) const TRAILER: usize = 28;
const _: () = assert!(SEGMENT_SPAN + TRAILER as u64 <= SEGMENT_SIZE);

const TRAILER_MAGIC: [u8; 8] = *b"LPGWALS\0";

/// The trailer of a segment of the database `uuid`.
pub(crate) fn encode_trailer(uuid: &[u8; 16]) -> [u8; TRAILER] {
    let mut t = [0u8; TRAILER];
    t[4..12].copy_from_slice(&TRAILER_MAGIC);
    t[12..28].copy_from_slice(uuid);
    let crc = crc32c::crc32c(&t[4..]);
    t[0..4].copy_from_slice(&crc.to_le_bytes());
    t
}

/// The database UUID a segment's trailer holds, or `None` if it is damaged.
fn decode_trailer(t: &[u8; TRAILER]) -> Option<[u8; 16]> {
    let crc = u32::from_le_bytes(t[0..4].try_into().expect("4-byte field"));
    (crc == crc32c::crc32c(&t[4..]) && t[4..12] == TRAILER_MAGIC)
        .then(|| t[12..28].try_into().expect("16-byte field"))
}

/// Checks that the segment `file`, named `name`, belongs to the database
/// `uuid`.
///
/// # Errors
///
/// [`Error::Corruption`] for a segment of another database or with a
/// damaged trailer; [`Error::Io`].
pub(crate) fn check_database(file: &dyn StorageFile, name: &str, uuid: &[u8; 16]) -> Result<()> {
    let mut t = [0u8; TRAILER];
    // A short read leaves zeros, which fail the checksum.
    file.read_at(&mut t, SEGMENT_SPAN)?;
    match decode_trailer(&t) {
        Some(u) if u == *uuid => Ok(()),
        Some(_) => Err(Error::Corruption(format!(
            "WAL segment {name} belongs to another database than CONTROL"
        ))),
        None => Err(Error::Corruption(format!(
            "the trailer of WAL segment {name} fails its checksum"
        ))),
    }
}

/// Frame kind of a frame that is not the last of its group.
pub(crate) const KIND_RECORDS: u8 = 1;
/// Frame kind of a commit frame, the last of its group.
pub(crate) const KIND_COMMIT: u8 = 2;

/// Bytes the open group's buffer and the writer's buffer take together,
/// at most (TS-08, TS-09 Open-group buffer).
pub(crate) const GROUP_BUFFERS: u64 = 1 << 20;

/// Frames each of the two group buffers holds for memory cap `cap`: half of
/// the smaller of [`GROUP_BUFFERS`] and `cap / 16`, and at least 4, so that
/// a frame being filled, the longest record and the `COMMIT` record always
/// fit after a flush.
pub(crate) fn group_buffer_frames(cap: u64) -> usize {
    let bytes = GROUP_BUFFERS.min(cap / 16) / 2;
    ((bytes / FRAME_BYTES) as usize).max(4)
}

/// Bytes of the zero buffer a new segment is written from.
const ZERO_CHUNK: usize = 1 << 20;

/// A zero buffer that starts at a page boundary.
#[repr(C, align(4096))]
pub(crate) struct ZeroChunk(pub(crate) [u8; ZERO_CHUNK]);

/// The zeros a new segment is written from ([`Wal::create_segment`]), and
/// those a spill run is padded with (`spill::pad`). A
/// zero-initialised static takes no heap and no charge: until then a 1 MiB
/// `Vec` was allocated for each segment creation, outside the memory cap
/// (design D13; rmp #88).
// PERF: page-aligned, so that the cost of the kernel's copy does not depend
// on where the linker places the static (rmp #320).
pub(crate) static ZEROS: ZeroChunk = ZeroChunk([0; ZERO_CHUNK]);

/// Name of a segment being created, before it is renamed to its segment
/// name ([`Wal::create_segment`]). Not a segment name.
pub(crate) const TEMP_SEGMENT: &str = "wal-temp";

/// One frame of zeros.
static ZERO_FRAME: [u8; FRAME_SIZE] = [0; FRAME_SIZE];

/// Grows `frames` with zeroed frame slots to `len` bytes, a multiple of
/// [`FRAME_SIZE`]. Copies from [`ZERO_FRAME`] rather than `Vec::resize`,
/// which without optimisation (the test profile) fills byte by byte and
/// was 19 % of a recovery test's CPU time (`perf`, 2026-10-02).
fn grow_frames(frames: &mut Vec<u8>, len: usize) {
    while frames.len() < len {
        frames.extend_from_slice(&ZERO_FRAME);
    }
}

/// The stream offset where a record of header size `header` starts when
/// `len` stream bytes are taken: `len`, or the next frame boundary when
/// fewer than `header` bytes are left in the frame ([`record`] Placement).
fn placed(len: u64, header: usize) -> u64 {
    let used = len % PAYLOAD_BYTES;
    if used != 0 && PAYLOAD_BYTES - used < header as u64 {
        len - used + PAYLOAD_BYTES
    } else {
        len
    }
}

/// The counters a commit frame and `CONTROL` record (TS-05, TS-09): the
/// highest commit timestamp and the next element, catalog-object and token
/// identifiers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counters {
    /// Highest commit timestamp.
    pub(crate) commit_ts: u64,
    /// Next element identifier.
    pub(crate) next_element_id: u64,
    /// Next catalog object identifier.
    pub(crate) next_catalog_id: u64,
    /// Next token identifier.
    pub(crate) next_token_id: u64,
}

impl Counters {
    /// Each counter as the larger of `self` and `o` (TS-13 step 6).
    #[must_use]
    pub(crate) fn max(self, o: Counters) -> Counters {
        Counters {
            commit_ts: self.commit_ts.max(o.commit_ts),
            next_element_id: self.next_element_id.max(o.next_element_id),
            next_catalog_id: self.next_catalog_id.max(o.next_catalog_id),
            next_token_id: self.next_token_id.max(o.next_token_id),
        }
    }
}

/// The name of segment `lsn` of generation `g`: `wal-<g>-<lsn>`, the LSN as
/// 16 lowercase hexadecimal digits (TS-09).
pub(crate) fn segment_name(g: u64, lsn: u64) -> String {
    format!("wal-{g}-{lsn:016x}")
}

/// The generation and first LSN of a segment name, or `None` if `name` is
/// not exactly a segment name.
pub(crate) fn parse_segment_name(name: &OsStr) -> Option<(u64, u64)> {
    let (g, lsn) = name.to_str()?.strip_prefix("wal-")?.split_once('-')?;
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    if lsn.len() != 16 || !lsn.bytes().all(hex) {
        return None;
    }
    let g_value: u64 = g.parse().ok()?;
    if g_value.to_string() != g {
        return None;
    }
    Some((g_value, u64::from_str_radix(lsn, 16).ok()?))
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8-byte field"))
}

fn put_u64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// The commit record of a group, with the group's first LSN from its
/// commit frame's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CommitRecord {
    /// LSN of the group's first frame.
    pub(crate) first_lsn: u64,
    /// Lowest commit timestamp in the group.
    pub(crate) first_ts: u64,
    /// Counters after the group's last commit; `commit_ts` is the group's
    /// highest commit timestamp.
    pub(crate) counters: Counters,
}

/// The decoded header of a valid frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameHead {
    /// [`KIND_RECORDS`] or [`KIND_COMMIT`].
    pub(crate) kind: u8,
    /// Salt of the open that wrote it.
    pub(crate) salt: u64,
    /// Commit frame: offset of the `COMMIT` record in the payload.
    pub(crate) commit_at: usize,
    /// Commit frame: LSN of the group's first frame.
    pub(crate) first_lsn: u64,
}

/// Writes the header and checksum of frame `f` (exactly [`FRAME_SIZE`]
/// bytes), whose payload is already in place. A commit frame records the
/// offset `commit_at` of its `COMMIT` record and its group's first LSN
/// `first_lsn`; a records frame passes 0 for both.
pub(crate) fn seal_frame(
    f: &mut [u8],
    kind: u8,
    lsn: u64,
    salt: u64,
    commit_at: usize,
    first_lsn: u64,
) {
    debug_assert_eq!(f.len(), FRAME_SIZE);
    f[4] = kind;
    let at = u16::try_from(commit_at).expect("an offset in the payload");
    f[5..7].copy_from_slice(&at.to_le_bytes());
    f[7] = 0;
    put_u64(f, 8, lsn);
    put_u64(f, 16, salt);
    put_u64(f, 24, first_lsn);
    let crc = crc32c::crc32c(&f[4..]);
    f[0..4].copy_from_slice(&crc.to_le_bytes());
}

/// The commit record of a valid commit frame `f` with header `h`, or `None`
/// if the bytes at its record offset are not a `COMMIT` record.
pub(crate) fn commit_record(f: &[u8], h: &FrameHead) -> Option<CommitRecord> {
    let at = FRAME_HEADER + h.commit_at;
    match record::decode(&f[at..at + COMMIT_LEN])? {
        record::Record::Commit {
            first_ts, counters, ..
        } => Some(CommitRecord {
            first_lsn: h.first_lsn,
            first_ts,
            counters,
        }),
        _ => None,
    }
}

/// The header of frame `f` read at position `lsn`, or `None` if the frame
/// is not valid there: a short read, a checksum mismatch, an unknown kind,
/// a commit-record offset with no room for the record, or an LSN other
/// than `lsn` (TS-09).
pub(crate) fn decode_frame(f: &[u8], lsn: u64) -> Option<FrameHead> {
    if f.len() != FRAME_SIZE {
        return None;
    }
    let crc = u32::from_le_bytes(f[0..4].try_into().expect("4-byte field"));
    if crc != crc32c::crc32c(&f[4..]) || u64_at(f, 8) != lsn {
        return None;
    }
    let kind = f[4];
    let commit_at = usize::from(u16::from_le_bytes([f[5], f[6]]));
    let ok = match kind {
        KIND_RECORDS => commit_at == 0,
        KIND_COMMIT => commit_at + COMMIT_LEN <= PAYLOAD,
        _ => false,
    };
    ok.then(|| FrameHead {
        kind,
        salt: u64_at(f, 16),
        commit_at,
        first_lsn: u64_at(f, 24),
    })
}

/// The open group: the record stream committers have appended since the
/// writer last closed a group. Changed only under the commit latch.
///
/// Its buffer holds the frames from frame `base` of the group on; the
/// frames before `base` have been written to their segments by
/// [`Wal::make_room`]. The last frame in the buffer may be partly filled.
pub(crate) struct OpenGroup {
    /// Number of this group: 1 for the first group of an open.
    seq: u64,
    /// LSN of the group's first frame.
    start: u64,
    /// Frame slots from frame `base` on; each payload holds stream bytes.
    frames: Vec<u8>,
    /// Frame slots the buffer may hold.
    cap: usize,
    /// Index in the group of the first frame in `frames`.
    base: u64,
    /// Stream bytes taken, padding included.
    len: u64,
    /// Stream offset where the batch in progress started.
    batch: Option<u64>,
    /// The stream bytes, from the start of their frame, before the batch's
    /// start, once that frame has been written out; for an undo.
    saved: Vec<u8>,
    /// Commits that have joined.
    commits: u64,
    /// Internal batches that have joined (TS-09 Members).
    batches: u64,
    /// Lowest commit timestamp that joined.
    first_ts: u64,
    /// Counters after the last commit that joined.
    counters: Counters,
    /// The `COMMIT` record's flags ([`record::COMMIT_LARGE`]).
    flags: u8,
}

impl OpenGroup {
    /// An empty group numbered `seq`, starting at `start`, with a buffer of
    /// `cap` frame slots that reuses the allocation of `frames`.
    pub(crate) fn new(
        seq: u64,
        start: u64,
        mut frames: Vec<u8>,
        cap: usize,
        counters: Counters,
    ) -> OpenGroup {
        frames.clear();
        OpenGroup {
            seq,
            start,
            frames,
            cap,
            base: 0,
            len: 0,
            batch: None,
            saved: Vec::new(),
            commits: 0,
            batches: 0,
            first_ts: 0,
            counters,
            flags: 0,
        }
    }

    /// Marks the group as a large commit's: its `COMMIT` record carries
    /// [`record::COMMIT_LARGE`] (TS-16 Large path).
    pub(crate) fn mark_large(&mut self) {
        self.flags |= record::COMMIT_LARGE;
    }

    /// The group number.
    pub(crate) fn seq(&self) -> u64 {
        self.seq
    }

    /// LSN of the group's first frame.
    pub(crate) fn start(&self) -> u64 {
        self.start
    }

    /// The LSN just after stream byte `o - 1`: the end LSN of a record
    /// that ends at stream offset `o`, with `o > 0`.
    fn lsn_after(&self, o: u64) -> u64 {
        debug_assert!(o > 0);
        let last = o - 1;
        self.start
            + (last / PAYLOAD_BYTES) * FRAME_BYTES
            + FRAME_HEADER as u64
            + last % PAYLOAD_BYTES
            + 1
    }

    /// A page LSN for a page this group changes before its record is made:
    /// above the start of the group, so not durable before the group is,
    /// and at most its end (TS-09 Page LSN).
    pub(crate) fn provisional_lsn(&self) -> u64 {
        self.start + 1
    }

    /// Frames the group takes if closed now, its commit frame included.
    fn frame_count(&self) -> u64 {
        (placed(self.len, COMMIT_LEN) + COMMIT_LEN as u64).div_ceil(PAYLOAD_BYTES)
    }

    /// Whether the buffer holds a record of `need` bytes more, and the
    /// `COMMIT` record after it.
    pub(crate) fn has_room(&self, need: usize) -> bool {
        let end = placed(self.len, record::HEADER) + need as u64;
        let frames = (placed(end, COMMIT_LEN) + COMMIT_LEN as u64).div_ceil(PAYLOAD_BYTES);
        frames - self.base <= self.cap as u64
    }

    /// Appends the record `rec` to the stream and returns its end LSN. The
    /// caller has made room for it ([`Wal::make_room`]).
    pub(crate) fn append(&mut self, rec: &Encoded<'_>) -> u64 {
        debug_assert!(self.has_room(rec.len()), "room made before the append");
        let mut at = placed(self.len, record::HEADER);
        let end = at + rec.len() as u64;
        grow_frames(
            &mut self.frames,
            (end.div_ceil(PAYLOAD_BYTES) - self.base) as usize * FRAME_SIZE,
        );
        for part in rec.parts() {
            let mut b = part;
            while !b.is_empty() {
                let frame = (at / PAYLOAD_BYTES - self.base) as usize;
                let off = (at % PAYLOAD_BYTES) as usize;
                let n = b.len().min(PAYLOAD - off);
                let pos = frame * FRAME_SIZE + FRAME_HEADER + off;
                self.frames[pos..pos + n].copy_from_slice(&b[..n]);
                b = &b[n..];
                at += n as u64;
            }
        }
        self.len = end;
        self.lsn_after(end)
    }

    /// Starts a batch and returns its mark, for [`OpenGroup::rollback`].
    pub(crate) fn mark(&mut self) -> u64 {
        self.batch = Some(self.len);
        self.saved.clear();
        self.len
    }

    /// Ends the batch in progress: its records stay.
    pub(crate) fn end_batch(&mut self) {
        self.batch = None;
        self.saved.clear();
    }

    /// Gives back every stream byte taken since `mark` (TS-16 step 6 undo).
    /// Frames already written out from there on hold bytes that no valid
    /// group will ever cover: they are rewritten before this group's commit
    /// frame is written, or lie after it as frames of a group that is never
    /// closed.
    pub(crate) fn rollback(&mut self, mark: u64) {
        let frame = mark / PAYLOAD_BYTES;
        let off = (mark % PAYLOAD_BYTES) as usize;
        if frame >= self.base {
            let keep = (mark.div_ceil(PAYLOAD_BYTES) - self.base) as usize;
            self.frames.truncate(keep * FRAME_SIZE);
            if off != 0 {
                let at = (frame - self.base) as usize * FRAME_SIZE + FRAME_HEADER;
                self.frames[at + off..at + PAYLOAD].fill(0);
            }
        } else {
            debug_assert_eq!(self.saved.len(), off, "the batch's frame was saved");
            self.frames.clear();
            self.base = frame;
            if off != 0 {
                grow_frames(&mut self.frames, FRAME_SIZE);
                self.frames[FRAME_HEADER..FRAME_HEADER + off].copy_from_slice(&self.saved);
            }
        }
        self.len = mark;
        self.end_batch();
    }

    /// The lowest durable LSN at which every member (commit or internal
    /// batch) that has joined this group or an earlier one is durable: this
    /// group's end if a member has joined it, else its start. Positions only
    /// grow within a group and groups become durable in order, so once the
    /// durable LSN reaches this value, no joined member can still be lost
    /// (TS-16 step 6 undo).
    pub(crate) fn joined_durable_lsn(&self) -> u64 {
        if self.has_members() {
            self.end()
        } else {
            self.start
        }
    }

    /// The WAL end after this group if it were closed now: its frames and
    /// its commit frame.
    pub(crate) fn end(&self) -> u64 {
        self.start + self.frame_count() * FRAME_BYTES
    }

    /// Stream bytes taken (tests).
    #[cfg(test)]
    pub(crate) fn stream_len(&self) -> u64 {
        self.len
    }

    /// Records that a commit with timestamp `commit_ts` joined, leaving the
    /// counters at `counters`.
    pub(crate) fn join(&mut self, commit_ts: u64, counters: Counters) {
        if self.commits == 0 {
            self.first_ts = commit_ts;
        }
        self.commits += 1;
        self.counters = counters;
    }

    /// Records that an internal batch joined (TS-09 Members): it draws no
    /// commit timestamp and leaves the counters as they are.
    pub(crate) fn join_batch(&mut self) {
        self.batches += 1;
    }

    /// Whether any member, a commit or an internal batch, has joined: the
    /// writer then closes the group (TS-09 Members).
    pub(crate) fn has_members(&self) -> bool {
        self.commits > 0 || self.batches > 0
    }

    /// The completed frames not yet written out: `(first index, count)`.
    fn completed(&self) -> (u64, u64) {
        (self.base, self.len / PAYLOAD_BYTES - self.base)
    }

    /// Drops the first `n` frames of the buffer, written out: before they
    /// go, the bytes before the batch's start in its frame are saved for an
    /// undo.
    fn drop_written(&mut self, n: u64) {
        if let Some(m) = self.batch {
            let frame = m / PAYLOAD_BYTES;
            if frame >= self.base && frame < self.base + n {
                let at = (frame - self.base) as usize * FRAME_SIZE + FRAME_HEADER;
                let off = (m % PAYLOAD_BYTES) as usize;
                self.saved.clear();
                self.saved.extend_from_slice(&self.frames[at..at + off]);
            }
        }
        self.frames.drain(..n as usize * FRAME_SIZE);
        self.base += n;
    }

    /// Closes the group: the next group, numbered one higher, starts at this
    /// group's end with the allocation of `spare`.
    pub(crate) fn close(&mut self, spare: Vec<u8>) -> ClosedGroup {
        debug_assert!(self.batch.is_none(), "no batch in progress at a close");
        let next = OpenGroup::new(self.seq + 1, self.end(), spare, self.cap, self.counters);
        let g = std::mem::replace(self, next);
        // A group without commits records an empty range of commit
        // timestamps, its first above its last (TS-09 Members).
        let first_ts = if g.commits == 0 {
            g.counters.commit_ts + 1
        } else {
            g.first_ts
        };
        ClosedGroup {
            seq: g.seq,
            start: g.start,
            frames: g.frames,
            base: g.base,
            len: g.len,
            commits: g.commits,
            first_ts,
            counters: g.counters,
            flags: g.flags,
        }
    }

    /// Gives the buffer `frames` back to a group that has no record yet.
    fn reuse(&mut self, mut frames: Vec<u8>) {
        debug_assert_eq!(self.len, 0);
        frames.clear();
        self.frames = frames;
    }
}

/// A group the writer, or a checkpoint, has taken from the commit latch.
pub(crate) struct ClosedGroup {
    seq: u64,
    start: u64,
    frames: Vec<u8>,
    base: u64,
    len: u64,
    commits: u64,
    first_ts: u64,
    counters: Counters,
    flags: u8,
}

impl ClosedGroup {
    /// Index in the group of its commit frame.
    fn commit_frame(&self) -> u64 {
        placed(self.len, COMMIT_LEN) / PAYLOAD_BYTES
    }

    /// The WAL end after this group.
    fn end(&self) -> u64 {
        self.start + (self.commit_frame() + 1) * FRAME_BYTES
    }

    /// LSN of the first frame still to write.
    fn write_from(&self) -> u64 {
        self.start + self.base * FRAME_BYTES
    }

    /// Appends the `COMMIT` record and fills every frame header still to
    /// write, with `salt`.
    fn seal(&mut self, salt: u64) {
        let at = placed(self.len, COMMIT_LEN);
        let last = at / PAYLOAD_BYTES;
        let n = (last + 1 - self.base) as usize;
        grow_frames(&mut self.frames, n * FRAME_SIZE);
        self.frames.truncate(n * FRAME_SIZE);
        let commit_at = (at % PAYLOAD_BYTES) as usize;
        let rec = Encoded::commit(self.first_ts, &self.counters, self.flags);
        let pos = (n - 1) * FRAME_SIZE + FRAME_HEADER + commit_at;
        let mut w = pos;
        for part in rec.parts() {
            self.frames[w..w + part.len()].copy_from_slice(part);
            w += part.len();
        }
        let (base, start) = (self.base, self.start);
        for (i, f) in self
            .frames
            .as_chunks_mut::<FRAME_SIZE>()
            .0
            .iter_mut()
            .enumerate()
        {
            let index = base + i as u64;
            let lsn = start + index * FRAME_BYTES;
            if index < last {
                seal_frame(f, KIND_RECORDS, lsn, salt, 0, 0);
            } else {
                seal_frame(f, KIND_COMMIT, lsn, salt, commit_at, start);
            }
        }
    }
}
/// The segment files, by first LSN.
type SegmentMap = BTreeMap<u64, Arc<dyn StorageFile>>;

/// Progress shared by the writer, committers and the checkpointer.
#[derive(Default)]
struct Flow {
    /// Highest group number a committer has joined.
    joined: u64,
    /// Commits that have joined a group that is not yet durable.
    pending: u64,
    /// Commits the writer expects in the next group before it closes it:
    /// the last durable group's commits plus those that joined while it was
    /// written (gather window, module documentation).
    gather_target: u64,
    /// Highest group number that is durable.
    durable: u64,
    /// Counters of the last durable group.
    durable_counters: Counters,
    /// Highest group whose commit frame began to be written: its commits may
    /// be on stable storage from then on ([`Progress::begin_commit_frame`]).
    begun: u64,
    /// Set when the writer fails; every waiter then fails.
    failed: Option<(io::ErrorKind, String)>,
    /// Set by [`Wal::stop`].
    stop: bool,
    /// Set when the writer ends: a group not durable by then never is.
    ended: bool,
    /// Incremented by every undone commit (TS-16 step 6).
    undo_epoch: u64,
}

/// What the writer's wait for work ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Work {
    /// A joined group is not yet durable: close and write it. `true` if
    /// the writer waited a gather window.
    Group(bool),
    /// Stop: [`Progress::stop`] with every joined group durable, or a
    /// failure.
    Stop,
}

/// The progress of WAL groups shared by the writer, the committers and the
/// checkpointer: the groups joined, the durable group and LSN, and the
/// highest published commit timestamp (TS-16 steps 7-9). It does no file
/// I/O, so `loom` explores it as it runs (TS-30: commit latch and publish
/// order).
pub(crate) struct Progress {
    flow: Mutex<Flow>,
    /// The writer waits here for a joined group or a stop.
    writer_cv: Condvar,
    /// Committers and the checkpointer wait here for durability.
    durable_cv: Condvar,
    /// Highest published commit timestamp (TS-16 step 9).
    published: AtomicU64,
    /// The durable LSN, read by eviction (TS-08).
    durable_lsn: Arc<AtomicU64>,
    /// The commit timestamp of a large commit whose apply runs, 0 for
    /// none: its group is durable before its pages change, so nothing at or
    /// above it is published until the apply ends (TS-16 Large path, L4 to
    /// L6).
    held: AtomicU64,
}

impl Progress {
    /// Progress with the durable LSN `durable_lsn` and the counters of the
    /// last durable state, whose commit timestamp is published.
    pub(crate) fn new(durable_lsn: Arc<AtomicU64>, counters: Counters) -> Progress {
        Progress {
            flow: Mutex::new(Flow {
                durable_counters: counters,
                ..Flow::default()
            }),
            writer_cv: Condvar::new(),
            durable_cv: Condvar::new(),
            published: AtomicU64::new(counters.commit_ts),
            durable_lsn,
            held: AtomicU64::new(0),
        }
    }

    fn flow(&self) -> MutexGuard<'_, Flow> {
        // Flow updates are single assignments; a panic cannot leave them
        // half done.
        self.flow.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The highest published commit timestamp (TS-16 step 9). `SeqCst`, as
    /// the snapshot registry requires of every load of it (TS-14).
    pub(crate) fn published(&self) -> u64 {
        self.published.load(Ordering::SeqCst)
    }

    /// The published commit timestamp itself, which the snapshot registry
    /// registers (TS-14 Snapshot registry).
    pub(crate) fn published_ts(&self) -> &AtomicU64 {
        &self.published
    }

    /// The durable LSN.
    pub(crate) fn durable_lsn(&self) -> u64 {
        self.durable_lsn.load(Ordering::Acquire)
    }

    /// The durable LSN and the counters of the last durable group, read
    /// together (the `loom` model of publish order; tests that ask whether a
    /// refused large commit is on stable storage).
    #[cfg(any(loom, all(test, feature = "bolt")))]
    pub(crate) fn durable_point(&self) -> (u64, Counters) {
        let f = self.flow();
        (self.durable_lsn(), f.durable_counters)
    }

    /// The writer's wait for work (TS-09 Writer): until a joined group is
    /// not yet durable, a stop with every joined group durable, or a
    /// failure. With a group, it then waits the gather window: until as
    /// many commits have joined as `gather_target` expects, for at most
    /// `window` (module documentation).
    pub(crate) fn wait_for_group(&self, window: Duration) -> Work {
        let mut f = self.flow();
        loop {
            if f.failed.is_some() {
                return Work::Stop;
            }
            if f.joined > f.durable {
                break;
            }
            if f.stop {
                // Under the latch that found no group left: a commit that
                // joins after this point waits for no one.
                f.ended = true;
                drop(f);
                self.durable_cv.notify_all();
                return Work::Stop;
            }
            f = self
                .writer_cv
                .wait(f)
                .unwrap_or_else(PoisonError::into_inner);
        }
        // The gather window: committers join under the commit latch and
        // count themselves in `pending` before they release it. Under
        // `shuttle` it is not run: shuttle does not model time, and its
        // `wait_timeout` never times out (`shuttle-std` 0.1.2
        // `src/sync/condvar.rs:209-218`), while the window ends by timeout.
        let gather = f.gather_target >= 2 && !window.is_zero() && !cfg!(shuttle);
        if gather {
            let deadline = Instant::now() + window;
            while f.pending < f.gather_target && !f.stop && f.failed.is_none() {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if left.is_zero() {
                    break;
                }
                f = self
                    .writer_cv
                    .wait_timeout(f, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }
        Work::Group(gather)
    }

    /// Records that group `seq`, ending at WAL end `end`, with `commits`
    /// commits and the counters `counters`, is durable; publishes its
    /// commit timestamps; wakes its committers. Called by the writer after
    /// the group's sync, so a timestamp is published only once its group is
    /// durable, and in group order, so published timestamps only grow
    /// (TS-16 steps 8 and 9).
    pub(crate) fn group_durable(&self, seq: u64, end: u64, counters: Counters, commits: u64) {
        {
            // Under the flow latch, so that a checkpoint reads the durable
            // LSN and its counters together.
            let mut f = self.flow();
            // Release pairs with the Acquire loads of eviction and of the
            // checkpoint (TS-08 WAL before data).
            self.durable_lsn.store(end, Ordering::Release);
            f.durable = seq;
            f.durable_counters = counters;
            // Groups become durable in order, so timestamps are published
            // in order (TS-16 step 9). After the durable state above, so a
            // published timestamp is never above the durable counters.
            let held = self.held.load(Ordering::SeqCst);
            let ts = if held != 0 && counters.commit_ts >= held {
                held - 1
            } else {
                counters.commit_ts
            };
            self.published.fetch_max(ts, Ordering::SeqCst);
            f.pending = f.pending.saturating_sub(commits);
            f.gather_target = commits + f.pending;
        }
        self.durable_cv.notify_all();
    }

    /// Holds back the publication of commit timestamp `ts` and above, for
    /// a large commit at `ts` whose group becomes durable before its apply
    /// (TS-16 Large path, L4). Called under the commit latch.
    pub(crate) fn hold(&self, ts: u64) {
        self.held.store(ts, Ordering::SeqCst);
    }

    /// Ends [`Progress::hold`] and publishes `ts` (TS-16 Large path, L6).
    /// Called under the commit latch, after the apply.
    pub(crate) fn publish_held(&self, ts: u64) {
        let _f = self.flow();
        self.held.store(0, Ordering::SeqCst);
        self.published.fetch_max(ts, Ordering::SeqCst);
    }

    /// Counts a commit that has just joined group `seq` (TS-16 step 7).
    /// Called under the commit latch, so the writer cannot close the group
    /// before the commit is counted; wakes the writer.
    pub(crate) fn note_join(&self, seq: u64) {
        let mut f = self.flow();
        f.pending += 1;
        f.joined = f.joined.max(seq);
        drop(f);
        self.writer_cv.notify_one();
    }

    /// Records that an internal batch joined group `seq` (TS-09 Members),
    /// so the writer closes and writes the group. Not a commit: nothing
    /// waits for the group, and the gather window does not count it.
    pub(crate) fn note_member(&self, seq: u64) {
        let mut f = self.flow();
        f.joined = f.joined.max(seq);
        drop(f);
        self.writer_cv.notify_one();
    }

    /// Makes every current and later waiter of [`Progress::wait_durable`]
    /// fail with `kind` and `msg`.
    pub(crate) fn fail_waiters(&self, kind: io::ErrorKind, msg: String) {
        self.flow().failed = Some((kind, msg));
        self.durable_cv.notify_all();
    }

    /// Step 8 of TS-16: wakes the writer for group `seq` and waits until it
    /// is durable.
    ///
    /// # Errors
    ///
    /// The writer's failure, as [`Error::Io`] (the unusable latch is set);
    /// [`Error::WriterStopped`] once the writer has ended without group
    /// `seq` (the database is closing), so no call waits for a writer that
    /// no longer runs (rmp #413).
    pub(crate) fn wait_durable(&self, seq: u64) -> Result<()> {
        let mut f = self.flow();
        if f.joined < seq {
            f.joined = seq;
            self.writer_cv.notify_one();
        }
        loop {
            if f.durable >= seq {
                return Ok(());
            }
            if let Some((kind, msg)) = &f.failed {
                return Err(Error::Io(io::Error::new(*kind, msg.clone())));
            }
            if f.ended {
                return Err(Error::WriterStopped);
            }
            f = self
                .durable_cv
                .wait(f)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Records that the commit frame of group `seq` is about to be written.
    /// From here on a failure leaves the outcome of its commits unknown
    /// ([`Progress::outcome`]).
    ///
    /// # Errors
    ///
    /// The failure that the waiters were already told, when there is one: a
    /// commit that has failed for good must not be stored afterwards, so the
    /// frame must not be written.
    pub(crate) fn begin_commit_frame(&self, seq: u64) -> io::Result<()> {
        // Under the flow latch, as every waiter's failure: one of the two
        // comes first, and the other sees it.
        let mut f = self.flow();
        if let Some((kind, msg)) = &f.failed {
            return Err(io::Error::new(*kind, msg.clone()));
        }
        if f.ended {
            return Err(io::Error::other("the WAL writer has ended"));
        }
        f.begun = f.begun.max(seq);
        Ok(())
    }

    /// `e`, the failure of a commit of group `seq`, as its caller must see
    /// it: [`Error::CommitUnknown`] once the group's commit frame began to be
    /// written, `e` itself before. Called after the failure, which keeps the
    /// frame of a group not begun from being written
    /// ([`Progress::begin_commit_frame`]).
    pub(crate) fn outcome(&self, seq: u64, e: Error) -> Error {
        if self.flow().begun >= seq {
            Error::CommitUnknown(Box::new(e))
        } else {
            e
        }
    }

    /// The number of commits undone so far.
    pub(crate) fn undo_epoch(&self) -> u64 {
        self.flow().undo_epoch
    }

    /// Records an undone commit and wakes the waiters of
    /// [`Progress::wait_lsn`].
    pub(crate) fn note_undo(&self) {
        self.flow().undo_epoch += 1;
        self.durable_cv.notify_all();
    }

    /// See [`Wal::wait_lsn`].
    fn wait_lsn(&self, lsn: u64, epoch: u64, health: &Health) -> Result<bool> {
        let mut f = self.flow();
        loop {
            // The epoch first: after an undo, a page seen before it may hold
            // an older image again, whatever the durable LSN now is, and the
            // caller must visit it again.
            if f.undo_epoch != epoch {
                return Ok(false);
            }
            if self.durable_lsn() >= lsn {
                return Ok(true);
            }
            if let Some((kind, msg)) = &f.failed {
                return Err(Error::Io(io::Error::new(*kind, msg.clone())));
            }
            health.check()?;
            if f.ended {
                return Err(Error::WriterStopped);
            }
            // The writer flushes whatever has joined; a commit still in its
            // apply step joins or is undone, and both wake this wait.
            f = self
                .durable_cv
                .wait_timeout(f, std::time::Duration::from_millis(100))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Asks the writer to stop once every joined group is durable.
    pub(crate) fn stop(&self) {
        self.flow().stop = true;
        self.writer_cv.notify_all();
    }

    /// Whether the writer was asked to stop (tests).
    #[cfg(test)]
    pub(crate) fn stop_requested(&self) -> bool {
        self.flow().stop
    }
}

/// Figures of one checkpoint's step 5.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Recycled {
    /// Segments renamed to follow the newest one.
    pub(crate) renamed: u64,
    /// Segments removed.
    pub(crate) removed: u64,
}

/// The message waiters fail with when the writer thread panics.
pub(crate) const WRITER_PANICKED: &str = "the WAL writer panicked";

/// Fails the waiters of the WAL if the writer thread unwinds.
struct FailWaitersOnPanic<'a>(&'a Wal);

impl Drop for FailWaitersOnPanic<'_> {
    fn drop(&mut self) {
        if crate::sync::thread::panicking() {
            let _ = self.0.health.fail(Error::Unusable);
            self.0
                .fail_waiters(io::ErrorKind::Other, WRITER_PANICKED.into());
        }
    }
}

/// The WAL of one open database.
pub(crate) struct Wal {
    location: PathBuf,
    storage: Arc<dyn Storage>,
    generation: u64,
    /// Database UUID, for the trailer of each new segment.
    uuid: [u8; 16],
    /// Salt of this open (TS-09); set before the writer starts.
    salt: AtomicU64,
    segments: Mutex<SegmentMap>,
    /// Held for the whole creation of a segment and for recycling, so that
    /// one name change of the segment files runs at a time. The segment map
    /// is locked only to read or insert, never across a creation.
    create: Mutex<()>,
    /// Redo points of running backups: no segment that holds an LSN at or
    /// above the lowest one is recycled (TS-26 backup step 1).
    holds: Mutex<Vec<u64>>,
    health: Arc<Health>,
    sink: Arc<dyn MetricsSink>,
    /// Groups joined and durable, and the published timestamp.
    pub(crate) progress: Progress,
    /// Tests only: pause points (TS-30 R10).
    #[cfg(test)]
    pub(crate) points: TestPoints,
}

/// A test hook run at a pause point.
#[cfg(test)]
pub(crate) type Hook = Box<dyn Fn() + Send + Sync>;

/// A test hook run inside a logged write batch ([`TestPoints::batch_body`]):
/// it receives the number of pages the batch frees, and an error it returns
/// fails the batch, which is then undone.
#[cfg(test)]
pub(crate) type BatchHook = Box<dyn Fn(usize) -> crate::storage::error::Result<()> + Send + Sync>;

/// Test-only pause points: a test installs a hook that runs at a named
/// point, so it can order its own steps against the writer and the
/// committers without timing them (TS-30 R10). Turso consults an injected
/// hook at named state-machine boundaries the same way, only in test
/// builds (R-TURSO `core/mvcc/yield_points.rs:1-40`).
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestPoints {
    /// After a segment is created and its name is durable.
    pub(crate) segment_created: Mutex<Option<Hook>>,
    /// In the writer, after its health check and before it takes the
    /// commit latch to close a group.
    pub(crate) before_close: Mutex<Option<Hook>>,
    /// Gather windows the writer has opened.
    pub(crate) gathers: AtomicU64,
    /// In a commit, after its apply step and before it joins the open
    /// group, with the commit latch held (TS-16 between steps 6 and 7).
    pub(crate) after_apply: Mutex<Option<Hook>>,
    /// In a transaction's commit, once it is stored and before its locks are
    /// released (TS-16 between steps 9 and 10).
    pub(crate) after_commit: Mutex<Option<Hook>>,
    /// In a checkpoint, once step 1 has fixed the redo point and released
    /// the commit latch, before step 3 writes pages.
    pub(crate) checkpoint_fixed: Mutex<Option<Hook>>,
    /// In a checkpoint's step 3, before each wait of the revisit loop.
    pub(crate) checkpoint_revisit: Mutex<Option<Hook>>,
    /// In a drop of the database handle, once the threads have been asked
    /// to stop and before the drop waits for any of them.
    pub(crate) stops_requested: Mutex<Option<Hook>>,
    /// In a backup, after step 1, with the backup-or-load latch held.
    pub(crate) backup_started: Mutex<Option<Hook>>,
    /// In a backup, after the data file is copied and before `stop` is
    /// read (step 2), with its latches held.
    pub(crate) backup_copied: Mutex<Option<Hook>>,
    /// In a bulk build, after each page it writes, with no latch held but,
    /// for a fast load, the backup-or-load latch (the page-writing phase,
    /// [`crate::storage::btree::bulk`]).
    pub(crate) bulk_page: Mutex<Option<Hook>>,
    /// In every logged write batch, after its body has changed its pages
    /// and before its full-page images are logged, with the commit latch held: the
    /// point where a reader without the latch can see the batch half done,
    /// and where an error makes the batch undo itself (TS-16 step 6).
    pub(crate) batch_body: Mutex<Option<BatchHook>>,
    /// Ablation of the full-page rule (TS-10): when set, a logged batch
    /// logs a leaf or header change as its operation record even on the
    /// page's first change after the redo point. Only the torn-page tests
    /// set it, to show that recovery then fails.
    pub(crate) no_fpi: crate::sync::atomic::AtomicBool,
    /// Planted defect of the check-on-close test (rmp #105): when set,
    /// the WAL skips its `sync_dir` calls, after a segment is created and
    /// after one is recycled or removed, so the names it changes are not
    /// durable.
    pub(crate) skip_sync_dir: crate::sync::atomic::AtomicBool,
    /// Planted defect of the model-oracle test (rmp #105): when set, the
    /// next `SET` or `REMOVE` of a statement that changes a node's
    /// properties is dropped (the statement and its commit succeed without
    /// it), and the switch clears.
    pub(crate) drop_property_write: crate::sync::atomic::AtomicBool,
    /// Planted defect of the concurrent harness test (rmp #106): when
    /// set, the write-write rule (TS-15) passes every write, so two
    /// snapshot-isolation transactions can both commit a read-modify-write
    /// of one key: a lost update.
    pub(crate) no_write_write: crate::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl TestPoints {
    /// Runs the hook installed at `point`, if any.
    pub(crate) fn run(point: &Mutex<Option<Hook>>) {
        if let Some(hook) = point
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            hook();
        }
    }

    /// Runs the batch hook, if any, for a batch that frees `freed` pages.
    pub(crate) fn run_batch(&self, freed: usize) -> crate::storage::error::Result<()> {
        match self
            .batch_body
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            Some(hook) => hook(freed),
            None => Ok(()),
        }
    }
}

impl Wal {
    /// The WAL of generation `generation` in `location`, with the segment
    /// files recovery found, the durable LSN at `wal_end` and the counters
    /// of the last durable state.
    #[expect(
        clippy::too_many_arguments,
        reason = "the parts of an open database the WAL shares"
    )]
    pub(crate) fn new(
        location: &Path,
        storage: Arc<dyn Storage>,
        generation: u64,
        uuid: [u8; 16],
        segments: BTreeMap<u64, Box<dyn StorageFile>>,
        durable_lsn: Arc<AtomicU64>,
        counters: Counters,
        health: Arc<Health>,
        sink: Arc<dyn MetricsSink>,
    ) -> Wal {
        let segments = segments
            .into_iter()
            .map(|(lsn, f)| (lsn, Arc::from(f)))
            .collect();
        let wal = Wal {
            location: location.to_path_buf(),
            storage,
            generation,
            uuid,
            salt: AtomicU64::new(0),
            segments: Mutex::new(segments),
            create: Mutex::new(()),
            holds: Mutex::new(Vec::new()),
            health,
            sink,
            progress: Progress::new(durable_lsn, counters),
            #[cfg(test)]
            points: TestPoints::default(),
        };
        wal.report_size();
        wal
    }

    fn segments(&self) -> MutexGuard<'_, SegmentMap> {
        self.segments.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The creation latch. A creation that panicked left at most a
    /// `wal-temp` file, which the next creation or open removes.
    fn create_lock(&self) -> MutexGuard<'_, ()> {
        self.create.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The newest segment's first LSN.
    fn newest(&self) -> u64 {
        *self
            .segments()
            .keys()
            .next_back()
            .expect("open creates the first segment")
    }

    /// The path of segment `lsn`.
    pub(crate) fn segment_path(&self, lsn: u64) -> PathBuf {
        self.path(lsn)
    }

    /// Holds recycling at `lsn`: until [`Wal::release`], no segment that
    /// holds an LSN at or above it is recycled or removed (TS-26 backup
    /// step 1).
    pub(crate) fn hold(&self, lsn: u64) {
        self.holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(lsn);
    }

    /// Releases one hold at `lsn` (TS-26 backup step 4).
    pub(crate) fn release(&self, lsn: u64) {
        let mut h = self.holds.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = h.iter().position(|&x| x == lsn) {
            h.swap_remove(i);
        }
    }

    /// The lowest held LSN, `u64::MAX` if none.
    fn lowest_hold(&self) -> u64 {
        self.holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .copied()
            .min()
            .unwrap_or(u64::MAX)
    }

    /// Sets the salt of this open: the sequence number of the `CONTROL`
    /// slot written by open's checkpoint (TS-09).
    pub(crate) fn set_salt(&self, salt: u64) {
        self.salt.store(salt, Ordering::Release);
    }

    /// The salt of this open; 0 until [`Wal::set_salt`].
    pub(crate) fn salt(&self) -> u64 {
        self.salt.load(Ordering::Acquire)
    }

    /// The salt to seal frames with. A group sealed before the open has its
    /// salt would carry 0, below the salt of every group before it: the next
    /// open would not take it as part of the log, although pages it covers
    /// may be in the data file (TS-09 Salt; rmp #378).
    ///
    /// # Errors
    ///
    /// If no salt is set. The caller sets the unusable latch.
    fn sealing_salt(&self) -> io::Result<u64> {
        match self.salt() {
            0 => Err(io::Error::other(
                "a WAL frame would be sealed before this open has a salt",
            )),
            salt => Ok(salt),
        }
    }

    /// The durable LSN.
    pub(crate) fn durable_lsn(&self) -> u64 {
        self.progress.durable_lsn()
    }

    /// The highest published commit timestamp (TS-16 step 9), loaded
    /// `SeqCst` (TS-14 Snapshot registry).
    pub(crate) fn published(&self) -> u64 {
        self.progress.published()
    }

    /// The database's UUID, which never changes. The control file holds it
    /// too, behind a lock that is held while the file is synced.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "the Bolt server endpoint is the first caller")
    )]
    pub(crate) fn database_uuid(&self) -> [u8; 16] {
        self.uuid
    }

    /// The first LSN of each segment, in order.
    pub(crate) fn segment_lsns(&self) -> Vec<u64> {
        self.segments().keys().copied().collect()
    }

    fn path(&self, lsn: u64) -> PathBuf {
        self.location.join(segment_name(self.generation, lsn))
    }

    fn report_size(&self) {
        let n = self.segments().len() as u64;
        self.sink.gauge(SIZE, n * SEGMENT_SIZE);
    }

    /// Syncs the database directory, which makes the segment names the
    /// WAL changed durable. The test-only switch
    /// [`TestPoints::skip_sync_dir`] skips it (a planted defect).
    fn sync_location(&self) -> io::Result<()> {
        #[cfg(test)]
        if self
            .points
            .skip_sync_dir
            .load(crate::sync::atomic::Ordering::SeqCst)
        {
            return Ok(());
        }
        self.storage.sync_dir(&self.location)
    }

    /// Creates segment `lsn` (TS-09): the zeros and the trailer are written
    /// to [`TEMP_SEGMENT`] and synced, which is then renamed to the segment's
    /// name and made durable with `sync_dir`. A crash at any point leaves
    /// either no file with the segment's name or a complete, synced one, so
    /// open never finds a partial segment under a segment name; open
    /// removes a leftover [`TEMP_SEGMENT`]. PostgreSQL creates a segment the
    /// same way: it fills and fsyncs `xlogtemp.<pid>`, installs it with
    /// `durable_rename` (R-PG `src/backend/access/transam/xlog.c:3343-3459,
    /// 3675-3720`), and removes leftover temporary segments at recovery
    /// (`RemoveTempXlogFiles`, `xlog.c:3940-3965`).
    ///
    /// On ENOSPC the temporary file is removed and the error returned with
    /// the database usable (FR-REC-007); any other failure sets the unusable
    /// latch. Called with the creation latch held, so one segment is
    /// created at a time; the segment map stays free for the writer and the
    /// committers meanwhile.
    fn create_segment(&self, lsn: u64) -> Result<Box<dyn StorageFile>> {
        let temp = self.location.join(TEMP_SEGMENT);
        let path = self.path(lsn);
        let file = match self.storage.create(&temp) {
            Ok(f) => f,
            Err(e) => return Err(self.io_failure(e)),
        };
        let mut at = 0;
        let mut r = Ok(());
        while at < SEGMENT_SIZE && r.is_ok() {
            r = file.write_at(&ZEROS.0, at);
            at += ZERO_CHUNK as u64;
        }
        let r = r
            .and_then(|()| file.write_at(&encode_trailer(&self.uuid), SEGMENT_SPAN))
            .and_then(|()| file.sync_data());
        if let Err(e) = r {
            drop(file);
            if is_no_space(&e) {
                // Leave no partial file for the next attempt to trip on.
                if let Err(e) = self
                    .storage
                    .remove(&temp)
                    .and_then(|()| self.sync_location())
                {
                    return Err(self.health.fail(e.into()));
                }
            }
            return Err(self.io_failure(e));
        }
        if let Err(e) = self
            .storage
            .rename(&temp, &path)
            .and_then(|()| self.sync_location())
        {
            return Err(self.health.fail(e.into()));
        }
        self.sink.counter(SEGMENTS_CREATED, 1);
        #[cfg(test)]
        TestPoints::run(&self.points.segment_created);
        Ok(file)
    }

    /// ENOSPC passes through; any other I/O error sets the unusable latch.
    fn io_failure(&self, e: io::Error) -> Error {
        let e = Error::from(e);
        if e.is_no_space() {
            e
        } else {
            self.health.fail(e)
        }
    }

    /// Makes sure the segment that holds LSN `end` exists, creating the
    /// missing segments after the newest one (TS-09 creation order). Called
    /// by a committer under the commit latch, before its commit joins, so
    /// that ENOSPC fails only that commit (FR-REC-007). A segment that
    /// already exists costs one look at the map; a creation in progress is
    /// waited for only when this commit needs a segment beyond the newest.
    ///
    /// # Errors
    ///
    /// ENOSPC, with the database usable; [`Error::Io`], which sets the
    /// unusable latch.
    pub(crate) fn ensure_through(&self, end: u64) -> Result<()> {
        loop {
            if self.newest() + SEGMENT_SPAN > end {
                return Ok(());
            }
            let _creating = self.create_lock();
            // Another creator may have added it while this one waited.
            let lsn = self.newest() + SEGMENT_SPAN;
            if lsn > end {
                continue;
            }
            let file = self.create_segment(lsn)?;
            self.segments().insert(lsn, Arc::from(file));
            self.report_size();
        }
    }

    /// Creates segment `lsn` if no segment exists yet (TS-13 step 8, empty
    /// log).
    ///
    /// # Errors
    ///
    /// As [`Wal::ensure_through`].
    pub(crate) fn create_first(&self, lsn: u64) -> Result<()> {
        let _creating = self.create_lock();
        if self
            .segments()
            .range(..=lsn)
            .next_back()
            .is_some_and(|(&f, _)| f + SEGMENT_SPAN > lsn)
        {
            return Ok(());
        }
        let file = self.create_segment(lsn)?;
        self.segments().insert(lsn, Arc::from(file));
        self.report_size();
        Ok(())
    }

    /// The segments that hold an LSN in `from..to`, by first LSN.
    fn segments_in(&self, from: u64, to: u64) -> Vec<(u64, Arc<dyn StorageFile>)> {
        let map = self.segments();
        let first = map
            .range(..=from)
            .next_back()
            .map(|(&k, _)| k)
            .unwrap_or(from);
        map.range(first..to)
            .map(|(&k, f)| (k, Arc::clone(f)))
            .collect()
    }

    /// Writes `frames`, sealed frame slots for the LSNs from `from` on, to
    /// their segments, one `write_at` per segment. If the last one is the
    /// commit frame of a group, `commits` is that group's number.
    fn write_frames(&self, from: u64, frames: &[u8], commits: Option<u64>) -> io::Result<()> {
        let end = from + frames.len() as u64;
        let mut lsn = from;
        for (first, file) in self.segments_in(from, end) {
            let limit = first + SEGMENT_SPAN;
            if lsn >= limit || lsn >= end {
                continue;
            }
            let stop = limit.min(end);
            let a = (lsn - from) as usize;
            let b = (stop - from) as usize;
            if stop == end
                && let Some(seq) = commits
            {
                self.progress.begin_commit_frame(seq)?;
            }
            file.write_at(&frames[a..b], lsn - first)?;
            lsn = stop;
        }
        if lsn != end {
            return Err(io::Error::other(format!(
                "no WAL segment holds LSN {lsn:#x}; the creation order was broken"
            )));
        }
        Ok(())
    }

    /// Writes the frames of `g` (sealed) that are still in its buffer, then
    /// syncs every segment the group touched, those of the frames
    /// [`Wal::make_room`] wrote out included. Returns the syncs made.
    fn write_group(&self, g: &ClosedGroup) -> io::Result<u64> {
        self.write_frames(g.write_from(), &g.frames, Some(g.seq))?;
        let touched = self.segments_in(g.start, g.end());
        for (_, file) in &touched {
            file.sync_data()?;
        }
        Ok(touched.len() as u64)
    }

    /// Seals, writes and syncs the closed group `g`, then records it
    /// durable and wakes its committers. Returns its buffer and its end.
    /// The caller has seen every earlier group durable.
    ///
    /// # Errors
    ///
    /// A failed write or sync, as [`Error::Io`]: the unusable latch is set
    /// and every waiter fails.
    fn persist(&self, mut g: ClosedGroup) -> Result<(Vec<u8>, u64)> {
        let written = self.sealing_salt().and_then(|salt| {
            g.seal(salt);
            self.write_group(&g)
        });
        match written {
            Ok(syncs) => {
                let end = g.end();
                // The group's metrics are sent before its commits are woken,
                // so a commit that has returned is counted (FR-OBS-001); the
                // flow latch below orders them before every waiter's return.
                let frames = (end - g.start) / FRAME_BYTES;
                self.sink.counter(GROUPS, 1);
                self.sink.counter(FRAMES, frames);
                self.sink.counter(APPENDED_BYTES, frames * FRAME_BYTES);
                self.sink.counter(FLUSHES, syncs);
                self.sink.histogram(APPEND_BATCH_SIZE, g.commits);
                self.progress
                    .group_durable(g.seq, end, g.counters, g.commits);
                Ok((g.frames, end))
            }
            Err(e) => {
                // The database is unusable now (TS-12), so the waiters'
                // error must not read as the ENOSPC that `Engine::commit`
                // documents as "nothing applied, database usable"
                // (FR-REC-007): a full device is reported as another kind,
                // its cause kept in the message.
                let kind = if is_no_space(&e) {
                    io::ErrorKind::Other
                } else {
                    e.kind()
                };
                let msg = format!("the WAL group write failed: {e}; the database is unusable");
                let _ = self.health.fail(Error::Io(e));
                self.fail_waiters(kind, msg.clone());
                Err(Error::Io(io::Error::new(kind, msg)))
            }
        }
    }

    /// TS-11 step 1, called with the commit latch held: waits until every
    /// group before the open group is durable, then, if a member has joined
    /// the open group, closes it, writes and syncs it, and records it
    /// durable. Afterwards the open group is empty and starts at the
    /// durable LSN, which is the WAL end: the redo point. The latch keeps
    /// members out meanwhile; the writer, which closes groups only under
    /// the latch, finds the group gone.
    ///
    /// # Errors
    ///
    /// The writer's failure; a failed write or sync, which sets the
    /// unusable latch (as [`Wal::persist`]); ENOSPC or [`Error::Io`] while
    /// a segment is created.
    pub(crate) fn write_open_group(&self, group: &mut OpenGroup) -> Result<()> {
        self.progress.wait_durable(group.seq - 1)?;
        if !group.has_members() {
            return Ok(());
        }
        self.ensure_through(group.end())?;
        self.health.check()?;
        let closed = group.close(Vec::new());
        let (frames, _) = self.persist(closed)?;
        group.reuse(frames);
        Ok(())
    }

    /// Makes room in the open group's buffer for a record of `need` bytes
    /// and the `COMMIT` record after it. Called by a committer with the
    /// commit latch held, before it latches the page the record changes.
    /// When the buffer is full, the completed frames are sealed and written
    /// to their segment positions, unsynced, once every earlier group is
    /// durable (TS-09 Ordering); the writer syncs them with the rest of the
    /// group.
    ///
    /// # Errors
    ///
    /// The writer's failure; ENOSPC or [`Error::Io`] while a segment is
    /// created (as [`Wal::ensure_through`]); a failed write, which sets the
    /// unusable latch.
    pub(crate) fn make_room(&self, group: &mut OpenGroup, need: usize) -> Result<()> {
        if group.has_room(need) {
            return Ok(());
        }
        self.progress.wait_durable(group.seq - 1)?;
        let (first, n) = group.completed();
        let from = group.start + first * FRAME_BYTES;
        self.ensure_through(from + n * FRAME_BYTES)?;
        self.health.check()?;
        let salt = self
            .sealing_salt()
            .map_err(|e| self.health.fail(e.into()))?;
        let bytes = n as usize * FRAME_SIZE;
        for (i, f) in group.frames[..bytes]
            .as_chunks_mut::<FRAME_SIZE>()
            .0
            .iter_mut()
            .enumerate()
        {
            seal_frame(f, KIND_RECORDS, from + i as u64 * FRAME_BYTES, salt, 0, 0);
        }
        self.write_frames(from, &group.frames[..bytes], None)
            .map_err(|e| self.health.fail(e.into()))?;
        group.drop_written(n);
        if !group.has_room(need) {
            return Err(self.health.fail(Error::Corruption(format!(
                "a WAL record of {need} bytes does not fit an empty group buffer"
            ))));
        }
        Ok(())
    }

    /// The writer loop of thread `lpg-wal` (TS-09 Writer). `close` takes the
    /// commit latch and closes the open group, reusing the given buffer.
    /// `precreate` asks another thread to run [`Wal::precreate`]. `written`
    /// receives the WAL end after each durable group (the volume trigger of
    /// TS-11). Returns when [`Wal::stop`] is called and every joined group
    /// is durable, or after a failure.
    pub(crate) fn run_writer(
        &self,
        mut close: impl FnMut(Vec<u8>) -> Option<ClosedGroup>,
        precreate: impl Fn(),
        written: impl Fn(u64),
        mut spare: Vec<u8>,
    ) {
        // A panic of this thread fails every waiter instead of leaving it
        // blocked: no group can become durable any more.
        let _guard = FailWaitersOnPanic(self);
        // Half the duration of the last group's write and sync: the longest
        // gather window (module documentation).
        let mut window = Duration::ZERO;
        loop {
            match self.progress.wait_for_group(window) {
                Work::Stop => return,
                Work::Group(_gathered) =>
                {
                    #[cfg(test)]
                    if _gathered {
                        self.points.gathers.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            if self.health.is_unusable() {
                self.fail_waiters(io::ErrorKind::Other, "the database is unusable".into());
                return;
            }
            #[cfg(test)]
            TestPoints::run(&self.points.before_close);
            let Some(g) = close(std::mem::take(&mut spare)) else {
                // `close` refuses a group once the database is unusable
                // (TS-12): its commits fail instead of becoming durable.
                if self.health.is_unusable() {
                    self.fail_waiters(io::ErrorKind::Other, "the database is unusable".into());
                    return;
                }
                continue;
            };
            let started = Instant::now();
            match self.persist(g) {
                Ok((frames, end)) => {
                    window = started.elapsed() / 2;
                    spare = frames;
                    if self.needs_precreate(end) {
                        precreate();
                    }
                    written(end);
                }
                Err(_) => return,
            }
        }
    }

    /// Whether the WAL end `end` is past three quarters of the newest
    /// segment, so that the next one should be created ahead of use.
    fn needs_precreate(&self, end: u64) -> bool {
        end >= self.newest() + SEGMENT_SPAN / 4 * 3
    }

    /// Creates the segment after the newest one once the durable LSN is
    /// past three quarters of the newest, so that committers rarely create
    /// one (PostgreSQL `PreallocXlogFiles`, R-PG
    /// `src/backend/access/transam/xlog.c:3802-3824`). Runs on the
    /// checkpointer thread when the writer asks for it. A failure here fails
    /// no commit: ENOSPC is left for the committer that needs the segment;
    /// any other error sets the unusable latch.
    pub(crate) fn precreate(&self) {
        if self.health.is_unusable() {
            return;
        }
        let _creating = self.create_lock();
        if !self.needs_precreate(self.durable_lsn()) {
            return;
        }
        let lsn = self.newest() + SEGMENT_SPAN;
        if let Ok(file) = self.create_segment(lsn) {
            self.segments().insert(lsn, Arc::from(file));
            self.report_size();
        }
    }

    /// Counts a commit that has just joined group `seq` (TS-16 step 7);
    /// see [`Progress::note_join`].
    pub(crate) fn note_join(&self, seq: u64) {
        self.progress.note_join(seq);
    }

    /// Records that an internal batch joined group `seq` (TS-09 Members);
    /// see [`Progress::note_member`].
    pub(crate) fn note_member(&self, seq: u64) {
        self.progress.note_member(seq);
    }

    /// Makes every current and later waiter of [`Wal::wait_durable`] fail
    /// with `kind` and `msg`.
    fn fail_waiters(&self, kind: io::ErrorKind, msg: String) {
        self.progress.fail_waiters(kind, msg);
    }

    /// Step 8 of TS-16: wakes the writer for group `seq` and waits until it
    /// is durable.
    ///
    /// # Errors
    ///
    /// As [`Progress::wait_durable`].
    pub(crate) fn wait_durable(&self, seq: u64) -> Result<()> {
        self.progress.wait_durable(seq)
    }

    /// The failure `e` of a commit of group `seq`, as its caller must see it;
    /// see [`Progress::outcome`].
    pub(crate) fn outcome(&self, seq: u64, e: Error) -> Error {
        self.progress.outcome(seq, e)
    }

    /// The number of commits undone so far.
    pub(crate) fn undo_epoch(&self) -> u64 {
        self.progress.undo_epoch()
    }

    /// Records an undone commit and wakes the waiters of
    /// [`Wal::wait_lsn`].
    pub(crate) fn note_undo(&self) {
        self.progress.note_undo();
    }

    /// Returns `false` as soon as a commit has been undone since `epoch`
    /// was read, even if `lsn` is durable: an undone commit gives its frame
    /// positions back, so `lsn` may never become durable, and it puts pages
    /// back to older images that the caller must visit again. Otherwise
    /// waits until the durable LSN reaches `lsn` and returns `true`.
    ///
    /// # Errors
    ///
    /// The writer's failure, or [`Error::Unusable`].
    pub(crate) fn wait_lsn(&self, lsn: u64, epoch: u64) -> Result<bool> {
        self.progress.wait_lsn(lsn, epoch, &self.health)
    }

    /// Asks the writer to stop once every joined group is durable.
    pub(crate) fn stop(&self) {
        self.progress.stop();
    }

    /// Step 5 of TS-11: each segment that holds only LSNs below `redo` and
    /// below every backup hold ([`Wal::hold`]) is renamed to follow the
    /// newest segment, or removed when the segments after the one holding
    /// `wal_end` already hold at least `used` LSNs, the WAL used since the
    /// previous checkpoint. Each rename or removal is made durable with its
    /// own `sync_dir` before the next one, and before a renamed segment can
    /// be written.
    ///
    /// # Errors
    ///
    /// [`Error::Io`], which sets the unusable latch.
    pub(crate) fn recycle(&self, redo: u64, wal_end: u64, used: u64) -> Result<Recycled> {
        let _creating = self.create_lock();
        let limit = redo.min(self.lowest_hold());
        let mut segs = self.segments();
        let old: Vec<u64> = segs
            .keys()
            .copied()
            .filter(|&f| f + SEGMENT_SPAN <= limit)
            .collect();
        if old.is_empty() {
            return Ok(Recycled::default());
        }
        let mut out = Recycled::default();
        let holder = segs
            .range(..=wal_end)
            .next_back()
            .map_or(wal_end, |(&f, _)| f);
        let mut newest = *segs.keys().next_back().expect("segments exist");
        for lsn in old {
            let file = segs.remove(&lsn).expect("listed segment");
            let ahead = newest - holder;
            // Each rename or removal is made durable before the next, as
            // PostgreSQL's `durable_rename` and `durable_unlink` do per
            // segment (R-PG `src/backend/access/transam/xlog.c:3714,
            // 4184`; `src/common/file_utils.c:483`). With one `sync_dir`
            // for several renames, a crash could keep a later rename
            // without an earlier one; open would then find a gap in the
            // chain of segments and refuse the database (TS-13 step 4).
            let r = if ahead >= used {
                drop(file);
                out.removed += 1;
                self.storage.remove(&self.path(lsn))
            } else {
                let to = newest + SEGMENT_SPAN;
                newest = to;
                out.renamed += 1;
                segs.insert(to, file);
                self.storage.rename(&self.path(lsn), &self.path(to))
            };
            r.and_then(|()| self.sync_location())
                .map_err(|e| self.health.fail(e.into()))?;
        }
        drop(segs);
        self.report_size();
        Ok(out)
    }
}

#[cfg(test)]
pub(crate) mod tests;
