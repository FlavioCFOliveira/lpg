use std::path::Path;

use super::record::{Record, decode};
use super::*;
use crate::storage::FsStorage;
use crate::storage::btree::node::{Change, Stamps, Value};

/// A valid group found on disk.
#[derive(Debug, Clone)]
pub(crate) struct DiskGroup {
    pub(crate) start: u64,
    pub(crate) record: CommitRecord,
    /// LSN of its commit frame.
    pub(crate) commit: u64,
    /// The page of each page record, in stream order.
    pub(crate) pages: Vec<u64>,
    /// The kind of each record, in stream order, the `COMMIT` record last.
    pub(crate) kinds: Vec<u8>,
}

/// The segments of generation `g` in `dir`, read through [`FsStorage`] (the
/// durable state when the database runs on a `FaultStorage`), by first LSN.
pub(crate) fn durable_segments(dir: &Path, g: u64) -> BTreeMap<u64, Vec<u8>> {
    let mut out = BTreeMap::new();
    for name in FsStorage.list(dir).unwrap() {
        if let Some((gen_, lsn)) = parse_segment_name(&name)
            && gen_ == g
        {
            let f = FsStorage.open(&dir.join(&name)).unwrap();
            let mut b = vec![0u8; f.len().unwrap() as usize];
            f.read_at(&mut b, 0).unwrap();
            out.insert(lsn, b);
        }
    }
    out
}

/// The frame at `lsn` in `segs`, if the bytes exist.
pub(crate) fn frame_at(segs: &BTreeMap<u64, Vec<u8>>, lsn: u64) -> Option<&[u8]> {
    let (&first, b) = segs.range(..=lsn).next_back()?;
    let off = (lsn - first) as usize;
    if lsn + FRAME_BYTES > first + SEGMENT_SPAN || off + FRAME_SIZE > b.len() {
        return None;
    }
    Some(&b[off..off + FRAME_SIZE])
}

/// The records of a group whose payloads, in order, are `stream`, and whose
/// `COMMIT` record starts at stream offset `commit`: each as its bytes and
/// its end offset in the stream, the `COMMIT` record last. Parses as
/// recovery does (TS-09 Records, placement rule).
pub(crate) fn stream_records(stream: &[u8], commit: usize) -> Vec<(Vec<u8>, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < commit {
        let left = PAYLOAD - at % PAYLOAD;
        if left < record::HEADER {
            at += left;
            continue;
        }
        let len = record::declared_len(&stream[at..]);
        if len == 0 {
            at += left;
            continue;
        }
        out.push((stream[at..at + len].to_vec(), at + len));
        at += len;
    }
    assert_eq!(at, commit, "the records end where the COMMIT record starts");
    out.push((
        stream[commit..commit + record::COMMIT_LEN].to_vec(),
        commit + record::COMMIT_LEN,
    ));
    out
}

fn sample_frame(lsn: u64, salt: u64) -> Vec<u8> {
    let mut f = vec![0u8; FRAME_SIZE];
    f[FRAME_HEADER + 100] = 0x5A;
    seal_frame(&mut f, KIND_RECORDS, lsn, salt, 0, 0);
    f
}

#[test]
fn frame_geometry() {
    assert_eq!(FRAME_SIZE, 8224);
    assert_eq!(SEGMENT_FRAMES, 2040);
    assert_eq!(SEGMENT_SPAN, 0x00FF_FF00);
    const { assert!(SEGMENT_SPAN <= SEGMENT_SIZE) };
}

/// rmp #489: a segment's trailer names its database; any flipped bit of it,
/// or a segment without one, is corruption.
#[test]
fn a_segment_trailer_names_its_database_and_detects_every_flipped_bit() {
    let dir = crate::test_support::test_dirs().remove(0);
    let f = FsStorage.create(&dir.path().join("segment")).unwrap();
    f.set_len(SEGMENT_SIZE).unwrap();
    let uuid = [0xA5; 16];
    let check = |uuid| match check_database(&*f, "s", uuid) {
        Ok(()) => String::new(),
        Err(Error::Corruption(e)) => e,
        Err(e) => panic!("{e}"),
    };
    assert!(check(&uuid).contains("fails its checksum"));
    let t = encode_trailer(&uuid);
    f.write_at(&t, SEGMENT_SPAN).unwrap();
    assert_eq!(check(&uuid), "");
    assert!(check(&[0xA4; 16]).contains("belongs to another database"));
    for bit in 0..TRAILER * 8 {
        let mut bad = t;
        bad[bit / 8] ^= 1 << (bit % 8);
        f.write_at(&bad, SEGMENT_SPAN).unwrap();
        assert!(check(&uuid).contains("fails its checksum"), "bit {bit}");
    }
}

/// rmp #320: a new segment is written from whole pages of zeros, wherever
/// the linker places them, so that the cost of the kernel's copy does not
/// change with code that is not lpg's.
#[test]
fn the_zeros_of_a_new_segment_start_at_a_page_boundary() {
    assert_eq!(ZEROS.0.as_ptr().addr() % 4096, 0);
    assert_eq!(size_of_val(&ZEROS), ZERO_CHUNK);
    assert_eq!(SEGMENT_SIZE % ZERO_CHUNK as u64, 0);
    assert!(ZEROS.0.iter().all(|&b| b == 0));
}

#[test]
fn segment_names_round_trip_and_reject_near_misses() {
    let n = segment_name(3, 0x00FF_FF00);
    assert_eq!(n, "wal-3-0000000000ffff00");
    assert_eq!(parse_segment_name(OsStr::new(&n)), Some((3, 0x00FF_FF00)));
    for bad in [
        "wal-3-0000000000FFFF00",
        "wal-03-0000000000ffff00",
        "wal-3-000000000ffff00",
        "wal-3-0000000000ffff00.tmp",
        "wal--0000000000ffff00",
        "data-3",
    ] {
        assert_eq!(parse_segment_name(OsStr::new(bad)), None, "{bad}");
    }
}

#[test]
fn frames_round_trip_and_every_bit_flip_or_wrong_position_is_rejected() {
    let f = sample_frame(5 * FRAME_BYTES, 9);
    assert_eq!(
        decode_frame(&f, 5 * FRAME_BYTES),
        Some(FrameHead {
            kind: KIND_RECORDS,
            salt: 9,
            commit_at: 0,
            first_lsn: 0,
        })
    );
    // At another position the LSN does not match (TS-09 recycled frames).
    assert_eq!(decode_frame(&f, 6 * FRAME_BYTES), None);
    assert_eq!(decode_frame(&f[..FRAME_SIZE - 1], 5 * FRAME_BYTES), None);
    let bits = (0..FRAME_HEADER * 8).chain((FRAME_HEADER * 8..FRAME_SIZE * 8).step_by(67));
    for bit in bits {
        let mut g = f.clone();
        g[bit / 8] ^= 1 << (bit % 8);
        assert_eq!(decode_frame(&g, 5 * FRAME_BYTES), None, "bit {bit}");
    }
    // A commit frame carries its record at the offset its header records,
    // and its group's first LSN.
    let mut c = vec![0u8; FRAME_SIZE];
    let counters = Counters {
        commit_ts: 6,
        next_element_id: 7,
        next_catalog_id: 8,
        next_token_id: 9,
    };
    let rec = Encoded::commit(4, &counters, 0).to_vec();
    c[FRAME_HEADER + 300..FRAME_HEADER + 300 + rec.len()].copy_from_slice(&rec);
    seal_frame(
        &mut c,
        KIND_COMMIT,
        5 * FRAME_BYTES,
        1,
        300,
        3 * FRAME_BYTES,
    );
    let h = decode_frame(&c, 5 * FRAME_BYTES).unwrap();
    assert_eq!(
        (h.kind, h.commit_at, h.first_lsn),
        (KIND_COMMIT, 300, 3 * FRAME_BYTES)
    );
    assert_eq!(
        commit_record(&c, &h),
        Some(CommitRecord {
            first_lsn: 3 * FRAME_BYTES,
            first_ts: 4,
            counters,
        })
    );
    // A record offset with no room for the record is not valid; a records
    // frame records none.
    seal_frame(
        &mut c,
        KIND_COMMIT,
        5 * FRAME_BYTES,
        1,
        PAYLOAD - COMMIT_LEN + 1,
        0,
    );
    assert_eq!(decode_frame(&c, 5 * FRAME_BYTES), None);
    seal_frame(&mut c, KIND_RECORDS, 5 * FRAME_BYTES, 1, 8, 0);
    assert_eq!(decode_frame(&c, 5 * FRAME_BYTES), None);
}

/// TS-09 Records: every kind round-trips through its encoding, and a
/// malformed record (wrong length, unknown kind, trailing bytes, an
/// `HDR_SET` field out of range) is rejected.
#[test]
fn every_record_kind_round_trips_and_malformed_records_are_rejected() {
    let image = vec![0xA5u8; PAGE_SIZE];
    let stamps = Stamps {
        created: 7,
        deleted: 9,
        version: true,
    };
    let encoded = [
        Encoded::fpi(3, &image),
        Encoded::leaf(4, 11, b"key", Change::Put(Value::Inline(b"value"), stamps)),
        Encoded::leaf(
            4,
            0,
            b"long",
            Change::Put(
                Value::Overflow {
                    len: 9000,
                    first: 77,
                },
                Stamps::new(5, 0),
            ),
        ),
        Encoded::leaf(5, 12, b"gone", Change::Delete),
        Encoded::leaf(6, 13, b"stamped", Change::Restamp(21)),
        Encoded::hdr_set(2, 1234),
        Encoded::commit(5, &Counters::default(), 0),
    ];
    let want = [
        Record::Fpi {
            page: 3,
            image: &image,
        },
        Record::Leaf {
            page: 4,
            freeze: 11,
            key: b"key",
            change: Change::Put(Value::Inline(b"value"), stamps),
        },
        Record::Leaf {
            page: 4,
            freeze: 0,
            key: b"long",
            change: Change::Put(
                Value::Overflow {
                    len: 9000,
                    first: 77,
                },
                Stamps::new(5, 0),
            ),
        },
        Record::Leaf {
            page: 5,
            freeze: 12,
            key: b"gone",
            change: Change::Delete,
        },
        Record::Leaf {
            page: 6,
            freeze: 13,
            key: b"stamped",
            change: Change::Restamp(21),
        },
        Record::HdrSet {
            field: 2,
            value: 1234,
        },
        Record::Commit {
            first_ts: 5,
            counters: Counters::default(),
            flags: 0,
        },
    ];
    for (e, w) in encoded.iter().zip(want) {
        let b = e.to_vec();
        assert_eq!(b.len(), e.len());
        assert_eq!(decode(&b), Some(w));
        let mut longer = b.clone();
        longer.push(0);
        assert_eq!(decode(&longer), None, "{w:?} with a trailing byte");
        assert_eq!(decode(&b[..b.len() - 1]), None, "{w:?} cut short");
    }
    assert_eq!(encoded[0].len(), record::FPI_LEN);
    assert_eq!(encoded[5].len(), record::HDR_LEN);
    assert_eq!(encoded[6].len(), record::COMMIT_LEN);
    let mut bad = Encoded::hdr_set(1, 5).to_vec();
    bad[record::PAGE_HEADER] = record::HDR_COUNT;
    assert_eq!(decode(&bad), None, "field out of range");
    bad = Encoded::hdr_set(1, 5).to_vec();
    bad[4] = 99;
    assert_eq!(decode(&bad), None, "unknown kind");
    // The logical records of a large commit (rmp #87) round-trip; a part
    // past its value's length is malformed.
    let put = Encoded::l_put(7, 9, b"key", 10, 4, b"abc").to_vec();
    assert_eq!(
        decode(&put),
        Some(Record::Logical {
            tree: 7,
            stamp: 9,
            put: true,
            key: b"key",
            total: 10,
            offset: 4,
            part: b"abc",
        })
    );
    assert_eq!(
        decode(&Encoded::l_put(7, 9, b"key", 6, 4, b"abc").to_vec()),
        None
    );
    assert_eq!(
        decode(&Encoded::l_del(7, 0, b"k").to_vec()),
        Some(Record::Logical {
            tree: 7,
            stamp: 0,
            put: false,
            key: b"k",
            total: 0,
            offset: 0,
            part: b"",
        })
    );
    assert_eq!(
        decode(&Encoded::l_tree(12, 1).to_vec()),
        Some(Record::LTree { id: 12, keys: 1 })
    );
    assert_eq!(
        decode(&Encoded::l_done(44).to_vec()),
        Some(Record::LDone { ts: 44 })
    );
    for kind in [record::L_PUT, record::L_DEL, record::L_DONE, record::L_TREE] {
        bad[4] = kind;
        assert_eq!(decode(&bad), None, "an HDR_SET body under kind {kind}");
    }
}

/// rmp #83 (TS-09 Records, TS-17): a `STATS_DELTA` record round-trips with
/// its flags, timestamp and items; a save marker is told apart; unknown
/// flags, and items beyond `STATS_ITEMS_MAX`, are malformed.
#[test]
fn a_stats_delta_record_round_trips_and_rejects_bad_flags() {
    let items = vec![7u8; record::STATS_ITEMS_MAX];
    for (saved, ts, items) in [
        (false, 9, &items[..]),
        (true, 4, &[][..]),
        (false, 1, &b"N"[..]),
    ] {
        let b = Encoded::stats_delta(saved, ts, items).to_vec();
        assert_eq!(b.len(), record::STATS_HEAD + items.len());
        assert!(b.len() <= record::MAX_RECORD);
        assert_eq!(decode(&b), Some(Record::StatsDelta { saved, ts, items }));
    }
    let mut bad = Encoded::stats_delta(false, 3, b"x").to_vec();
    bad[record::HEADER] = 2;
    assert_eq!(decode(&bad), None, "unknown flag");
    let mut long = Encoded::stats_delta(false, 3, &items).to_vec();
    long.push(0);
    let n = u32::try_from(long.len()).unwrap();
    long[..4].copy_from_slice(&n.to_le_bytes());
    assert_eq!(decode(&long), None, "items beyond the limit");
}

/// Bytes of a `LEAF_PUT` record with an inline value, before its key and
/// value.
const LEAF_PUT_HEAD: usize = record::PAGE_HEADER + 3 * 8 + 1 + 2 + 2;

/// The open group's stream: end LSNs count the frame headers between, a
/// record header never spans frames, a rollback gives the bytes back, and
/// the closed group seals one frame per payload with the `COMMIT` record
/// in the last, after zero padding when it does not fit.
#[test]
fn open_group_stream_rollback_and_close() {
    let start = 1000 * FRAME_BYTES;
    let mut g = OpenGroup::new(1, start, Vec::new(), 8, Counters::default());
    assert_eq!(
        g.end(),
        start + FRAME_BYTES,
        "an empty group is its commit frame"
    );
    let image = vec![0x11u8; PAGE_SIZE];
    // An FPI fills the first payload and 13 bytes of the second.
    let e1 = g.append(&Encoded::fpi(7, &image));
    assert_eq!(e1, start + FRAME_BYTES + FRAME_HEADER as u64 + 13);
    let m = g.mark();
    let e2 = g.append(&Encoded::leaf(9, 0, b"k", Change::Delete));
    assert!(e2 > e1);
    g.rollback(m);
    assert_eq!(g.stream_len(), m);
    let e2b = g.append(&Encoded::leaf(9, 0, b"x", Change::Delete));
    assert_eq!(e2b, e2, "a rolled-back position is reused");
    g.end_batch();
    // Fill the second payload to 3 bytes short of its end: the next
    // header starts the third frame.
    let used = (g.stream_len() % PAYLOAD as u64) as usize;
    let filler = vec![0u8; PAYLOAD - used - 3 - LEAF_PUT_HEAD];
    g.append(&Encoded::leaf(
        2,
        0,
        b"",
        Change::Put(Value::Inline(&filler), Stamps::NONE),
    ));
    assert_eq!(g.stream_len() % PAYLOAD as u64, PAYLOAD as u64 - 3);
    let e3 = g.append(&Encoded::hdr_set(0, 5));
    assert_eq!(
        e3,
        start + 2 * FRAME_BYTES + (FRAME_HEADER + record::HDR_LEN) as u64
    );
    g.join(5, Counters::default());
    g.join(
        6,
        Counters {
            commit_ts: 6,
            ..Counters::default()
        },
    );
    let mut closed = g.close(Vec::new());
    assert_eq!((g.seq(), g.end()), (2, start + 4 * FRAME_BYTES));
    closed.seal(77);
    assert_eq!(closed.frames.len(), 3 * FRAME_SIZE);
    let mut stream = Vec::new();
    for (i, f) in closed.frames.as_chunks::<FRAME_SIZE>().0.iter().enumerate() {
        let h = decode_frame(f, start + i as u64 * FRAME_BYTES).expect("valid frame");
        assert_eq!(h.salt, 77);
        stream.extend_from_slice(&f[FRAME_HEADER..]);
        if i == 2 {
            assert_eq!(h.kind, KIND_COMMIT);
            assert_eq!(h.commit_at, record::HDR_LEN);
            let r = commit_record(f, &h).unwrap();
            assert_eq!(
                (r.first_lsn, r.first_ts, r.counters.commit_ts),
                (start, 5, 6)
            );
        } else {
            assert_eq!(h.kind, KIND_RECORDS);
        }
    }
    let recs = stream_records(&stream, 2 * PAYLOAD + record::HDR_LEN);
    let kinds: Vec<u8> = recs.iter().map(|(b, _)| b[4]).collect();
    assert_eq!(
        kinds,
        [
            record::FPI,
            record::LEAF_DEL,
            record::LEAF_PUT,
            record::HDR_SET,
            record::COMMIT
        ]
    );
    // A COMMIT record that does not fit starts the next frame.
    let mut g = OpenGroup::new(1, 0, Vec::new(), 8, Counters::default());
    let filler = vec![0u8; PAYLOAD - 20 - LEAF_PUT_HEAD];
    g.append(&Encoded::leaf(
        2,
        0,
        b"",
        Change::Put(Value::Inline(&filler), Stamps::NONE),
    ));
    assert_eq!(g.stream_len(), PAYLOAD as u64 - 20);
    assert_eq!(g.end(), 2 * FRAME_BYTES);
}

/// An undo after the buffer's frames were written out restores the bytes
/// before the batch's start in its frame, so the stream equals that of a
/// group that never wrote out a frame.
#[test]
fn a_rollback_across_written_out_frames_restores_the_stream() {
    let image = vec![0x22u8; PAGE_SIZE];
    let mut a = OpenGroup::new(1, 0, Vec::new(), 4, Counters::default());
    let mut b = OpenGroup::new(1, 0, Vec::new(), 64, Counters::default());
    for g in [&mut a, &mut b] {
        g.append(&Encoded::leaf(1, 0, b"before", Change::Delete));
    }
    let m = a.mark();
    assert_eq!(b.mark(), m);
    for i in 0..6u64 {
        if !a.has_room(record::FPI_LEN) {
            let (first, n) = a.completed();
            assert!(n > 0 && first == a.base);
            a.drop_written(n);
        }
        a.append(&Encoded::fpi(i, &image));
        b.append(&Encoded::fpi(i, &image));
    }
    assert!(
        a.base > m / PAYLOAD as u64,
        "the batch's frame was written out"
    );
    a.rollback(m);
    b.rollback(m);
    for g in [&mut a, &mut b] {
        g.append(&Encoded::leaf(1, 0, b"after", Change::Delete));
    }
    let mut ca = a.close(Vec::new());
    let mut cb = b.close(Vec::new());
    assert_eq!(ca.end(), cb.end());
    ca.seal(1);
    cb.seal(1);
    let from = ca.base as usize * FRAME_SIZE;
    assert_eq!(ca.frames[..], cb.frames[from..]);
}

#[test]
fn group_buffers_hold_at_least_four_frames_and_at_most_1_mib() {
    assert_eq!(group_buffer_frames(0), 4);
    assert_eq!(group_buffer_frames(1 << 20), 4);
    assert_eq!(group_buffer_frames(8 << 20), (256 << 10) / FRAME_SIZE);
    assert_eq!(group_buffer_frames(1 << 40), (512 << 10) / FRAME_SIZE);
    assert!(2 * group_buffer_frames(1 << 40) * FRAME_SIZE <= GROUP_BUFFERS as usize);
}
#[test]
fn counters_max_is_per_field() {
    let a = Counters {
        commit_ts: 5,
        next_element_id: 1,
        next_catalog_id: 9,
        next_token_id: 0,
    };
    let b = Counters {
        commit_ts: 2,
        next_element_id: 8,
        next_catalog_id: 3,
        next_token_id: 4,
    };
    assert_eq!(
        a.max(b),
        Counters {
            commit_ts: 5,
            next_element_id: 8,
            next_catalog_id: 9,
            next_token_id: 4
        }
    );
}

/// Reads the valid groups on disk incrementally, from LSN `from`, through
/// [`FsStorage`]: the durable state when the database runs on a
/// `FaultStorage`, which applies writes to the wrapped storage only in
/// `sync_data`. Valid while no segment is recycled.
pub(crate) struct DurableScan {
    dir: std::path::PathBuf,
    generation: u64,
    files: BTreeMap<u64, Box<dyn StorageFile>>,
    next: u64,
    min_salt: u64,
    pub(crate) groups: Vec<DiskGroup>,
}

impl DurableScan {
    pub(crate) fn new(dir: &Path, generation: u64, from: u64) -> DurableScan {
        DurableScan {
            dir: dir.to_path_buf(),
            generation,
            files: BTreeMap::new(),
            next: from,
            min_salt: 0,
            groups: Vec::new(),
        }
    }

    fn frame(&mut self, lsn: u64, buf: &mut [u8]) -> Option<FrameHead> {
        let holds = |files: &BTreeMap<u64, Box<dyn StorageFile>>| {
            files
                .range(..=lsn)
                .next_back()
                .is_some_and(|(&f, _)| lsn + FRAME_BYTES <= f + SEGMENT_SPAN)
        };
        if !holds(&self.files) {
            for name in FsStorage.list(&self.dir).unwrap() {
                if let Some((g, first)) = parse_segment_name(&name)
                    && g == self.generation
                    && !self.files.contains_key(&first)
                {
                    self.files
                        .insert(first, FsStorage.open(&self.dir.join(&name)).unwrap());
                }
            }
            if !holds(&self.files) {
                return None;
            }
        }
        let (&first, file) = self.files.range(..=lsn).next_back()?;
        if file.read_at(buf, lsn - first).ok()? < FRAME_SIZE {
            return None;
        }
        decode_frame(buf, lsn)
    }

    /// Reads every further valid group now on disk.
    pub(crate) fn advance(&mut self) {
        let mut buf = vec![0u8; FRAME_SIZE];
        loop {
            let x = self.next;
            let mut lsn = x;
            let mut stream = Vec::new();
            let mut salts = Vec::new();
            loop {
                let Some(h) = self.frame(lsn, &mut buf) else {
                    return;
                };
                stream.extend_from_slice(&buf[FRAME_HEADER..]);
                if h.kind == KIND_RECORDS {
                    salts.push(h.salt);
                    lsn += FRAME_BYTES;
                    continue;
                }
                let Some(record) = commit_record(&buf, &h) else {
                    return;
                };
                if record.first_lsn != x
                    || h.salt < self.min_salt
                    || salts.iter().any(|&s| s != h.salt)
                {
                    return;
                }
                let commit = stream.len() - PAYLOAD + h.commit_at;
                let recs = stream_records(&stream, commit);
                let mut pages = Vec::new();
                let mut kinds = Vec::new();
                for (b, _) in &recs {
                    let r = decode(b).expect("a valid group holds well-formed records");
                    kinds.push(b[4]);
                    if let Some(p) = r.page() {
                        pages.push(p);
                    }
                }
                self.groups.push(DiskGroup {
                    start: x,
                    record,
                    commit: lsn,
                    pages,
                    kinds,
                });
                self.min_salt = h.salt;
                self.next = lsn + FRAME_BYTES;
                break;
            }
        }
    }

    /// Whether a durable group holds commit timestamp `ts`.
    pub(crate) fn holds(&mut self, ts: u64) -> bool {
        let found = |g: &[DiskGroup]| {
            g.iter()
                .any(|g| g.record.first_ts <= ts && ts <= g.record.counters.commit_ts)
        };
        if found(&self.groups) {
            return true;
        }
        self.advance();
        found(&self.groups)
    }
}

/// `loom` model of the commit latch and publish order (TS-30, TS-16 steps
/// 3, 7, 8 and 9): two committers draw timestamps and join groups under a
/// latch, as [`crate::tx::commit`] does; the writer closes each group under
/// the latch and marks it durable through the real [`Progress`]; the main
/// thread reads the published timestamp. In every interleaving, a committer
/// returns only once its timestamp is published, a published timestamp
/// never exceeds the durable counters, and published timestamps never
/// decrease.
#[cfg(loom)]
const PREEMPTIONS: usize = 3;

#[cfg(loom)]
#[test]
fn loom_published_timestamps_increase_and_never_exceed_the_durable_ones() {
    use crate::sync::{Arc, Mutex};
    // Four threads over two mutexes and two condition variables: the
    // preemptions are bounded, as loom's documentation advises for models
    // of this size (`loom` 0.7.2 `src/model.rs`, `preemption_bound`).
    let mut b = loom::model::Builder::new();
    b.preemption_bound = Some(PREEMPTIONS);
    b.check(|| {
        let progress = Arc::new(Progress::new(
            Arc::new(AtomicU64::new(0)),
            Counters::default(),
        ));
        // The commit latch over the counter and the open group: last
        // timestamp drawn, open group number, its commits.
        let latch = Arc::new(Mutex::new((0u64, 1u64, 0u64)));
        let committers: Vec<_> = (0..2)
            .map(|_| {
                let (p, latch) = (Arc::clone(&progress), Arc::clone(&latch));
                loom::thread::spawn(move || {
                    let mut l = latch.lock().unwrap();
                    l.0 += 1;
                    l.2 += 1;
                    let (ts, seq) = (l.0, l.1);
                    p.note_join(seq);
                    drop(l);
                    p.wait_durable(seq).unwrap();
                    assert!(p.published() >= ts, "returned before publication");
                })
            })
            .collect();
        let writer = {
            let (p, latch) = (Arc::clone(&progress), Arc::clone(&latch));
            loom::thread::spawn(move || {
                while p.wait_for_group(Duration::ZERO) != Work::Stop {
                    let (seq, last, commits) = {
                        let mut l = latch.lock().unwrap();
                        let g = (l.1, l.0, l.2);
                        l.1 += 1;
                        l.2 = 0;
                        g
                    };
                    assert!(commits > 0, "a group is closed only after a join");
                    let counters = Counters {
                        commit_ts: last,
                        ..Counters::default()
                    };
                    p.group_durable(seq, seq * FRAME_BYTES, counters, commits);
                }
            })
        };
        let a = progress.published();
        let (_, durable) = progress.durable_point();
        assert!(
            durable.commit_ts >= a,
            "published {a} above durable {durable:?}"
        );
        let b = progress.published();
        assert!(b >= a);
        for c in committers {
            c.join().unwrap();
        }
        progress.stop();
        writer.join().unwrap();
        assert_eq!(progress.published(), 2);
    });
}

/// `loom` model of the waits rmp #79 adds under the commit latch (TS-09
/// Open-group buffer, TS-11 step 1), over the real [`Progress`]: a
/// committer whose buffer is full waits, holding the latch, until the
/// group before its open group is durable ([`Wal::make_room`]); a
/// checkpoint, holding the latch, waits for the same and then makes the
/// open group durable itself ([`Wal::write_open_group`]); the writer closes
/// groups under the latch and makes them durable outside it. In every
/// interleaving nothing deadlocks, groups become durable in order, and
/// each committer returns only once its group is durable.
#[cfg(loom)]
#[test]
fn loom_waits_under_the_commit_latch_never_deadlock_and_keep_group_order() {
    use crate::sync::{Arc, Mutex};
    let mut b = loom::model::Builder::new();
    b.preemption_bound = Some(PREEMPTIONS);
    b.check(|| {
        let progress = Arc::new(Progress::new(
            Arc::new(AtomicU64::new(0)),
            Counters::default(),
        ));
        // The commit latch over the open group: its number and members,
        // and the highest group made durable, to check the order.
        let latch = Arc::new(Mutex::new((1u64, 0u64)));
        let order = Arc::new(Mutex::new(0u64));
        let durable = |p: &Progress, order: &Mutex<u64>, seq: u64, commits: u64| {
            let mut o = order.lock().unwrap();
            assert_eq!(*o + 1, seq, "groups become durable in order");
            *o = seq;
            drop(o);
            p.group_durable(seq, seq * FRAME_BYTES, Counters::default(), commits);
        };
        let committer = {
            let (p, latch) = (Arc::clone(&progress), Arc::clone(&latch));
            loom::thread::spawn(move || {
                for _ in 0..2 {
                    let mut l = latch.lock().unwrap();
                    // A full buffer: the earlier group must be durable.
                    p.wait_durable(l.0 - 1).unwrap();
                    l.1 += 1;
                    let seq = l.0;
                    p.note_join(seq);
                    drop(l);
                    p.wait_durable(seq).unwrap();
                }
            })
        };
        let checkpoint = {
            let (p, latch, order) = (
                Arc::clone(&progress),
                Arc::clone(&latch),
                Arc::clone(&order),
            );
            loom::thread::spawn(move || {
                let mut l = latch.lock().unwrap();
                p.wait_durable(l.0 - 1).unwrap();
                if l.1 > 0 {
                    durable(&p, &order, l.0, l.1);
                    l.0 += 1;
                    l.1 = 0;
                }
            })
        };
        let writer = {
            let (p, latch, order) = (
                Arc::clone(&progress),
                Arc::clone(&latch),
                Arc::clone(&order),
            );
            loom::thread::spawn(move || {
                while p.wait_for_group(Duration::ZERO) != Work::Stop {
                    let taken = {
                        let mut l = latch.lock().unwrap();
                        (l.1 > 0).then(|| {
                            let g = (l.0, l.1);
                            l.0 += 1;
                            l.1 = 0;
                            g
                        })
                    };
                    if let Some((seq, commits)) = taken {
                        durable(&p, &order, seq, commits);
                    }
                }
            })
        };
        committer.join().unwrap();
        checkpoint.join().unwrap();
        progress.stop();
        writer.join().unwrap();
    });
}

/// `loom` model of a commit that races the stop of the writer (rmp #413),
/// over the real [`Progress`]: the committer joins a group and waits for
/// it while the writer is stopped. In every interleaving the wait ends:
/// with success only if the writer made the group durable, else with
/// [`Error::WriterStopped`].
#[cfg(loom)]
#[test]
fn loom_no_commit_waits_for_a_stopped_writer() {
    use crate::sync::{Arc, Mutex};
    loom::model(|| {
        let progress = Arc::new(Progress::new(
            Arc::new(AtomicU64::new(0)),
            Counters::default(),
        ));
        // The commit latch over the open group: its number and members.
        let latch = Arc::new(Mutex::new((1u64, 0u64)));
        let writer = {
            let (p, latch) = (Arc::clone(&progress), Arc::clone(&latch));
            loom::thread::spawn(move || {
                let mut written = 0;
                while p.wait_for_group(Duration::ZERO) != Work::Stop {
                    let mut l = latch.lock().unwrap();
                    let (seq, commits) = *l;
                    *l = (seq + 1, 0);
                    drop(l);
                    p.group_durable(seq, seq * FRAME_BYTES, Counters::default(), commits);
                    written = seq;
                }
                written
            })
        };
        let committer = {
            let (p, latch) = (Arc::clone(&progress), Arc::clone(&latch));
            loom::thread::spawn(move || {
                let mut l = latch.lock().unwrap();
                l.1 += 1;
                let seq = l.0;
                p.note_join(seq);
                drop(l);
                match p.wait_durable(seq) {
                    Ok(()) => true,
                    Err(Error::WriterStopped) => false,
                    Err(e) => panic!("{e}"),
                }
            })
        };
        progress.stop();
        let durable = committer.join().unwrap();
        assert_eq!(writer.join().unwrap() == 1, durable);
    });
}

/// rmp #520: after a failure, the outcome of the commits is unknown only in
/// the groups whose commit frame began to be written, and no later frame is
/// written.
#[cfg(not(any(loom, shuttle)))]
#[test]
fn a_failure_leaves_only_the_groups_begun_in_doubt() {
    let p = Progress::new(Arc::new(AtomicU64::new(0)), Counters::default());
    p.note_join(1);
    p.begin_commit_frame(1).unwrap();
    // This one joined while group 1 was written.
    p.note_join(2);
    p.fail_waiters(io::ErrorKind::Other, "the device is gone".into());
    let failure = |seq| p.outcome(seq, p.wait_durable(seq).unwrap_err());
    assert!(matches!(failure(1), Error::CommitUnknown(e) if matches!(*e, Error::Io(_))));
    assert!(matches!(failure(2), Error::Io(_)));
    let e = p.begin_commit_frame(2).unwrap_err();
    assert!(e.to_string().contains("the device is gone"), "{e}");
    assert!(matches!(failure(2), Error::Io(_)));
}

/// `loom` model of a commit frame about to be written while the waiters are
/// failed (rmp #520), over the real [`Progress`]: a committer that is told a
/// failure other than [`Error::CommitUnknown`] is one whose frame is never
/// written.
#[cfg(loom)]
#[test]
fn loom_a_commit_that_failed_for_good_is_never_written() {
    use crate::sync::Arc;
    use crate::sync::atomic::AtomicBool;
    loom::model(|| {
        let progress = Arc::new(Progress::new(
            Arc::new(AtomicU64::new(0)),
            Counters::default(),
        ));
        progress.note_join(1);
        let written = Arc::new(AtomicBool::new(false));
        let writer = {
            let (p, written) = (Arc::clone(&progress), Arc::clone(&written));
            loom::thread::spawn(move || {
                if p.begin_commit_frame(1).is_ok() {
                    written.store(true, Ordering::SeqCst);
                }
            })
        };
        let committer = {
            let p = Arc::clone(&progress);
            loom::thread::spawn(move || {
                let e = p.wait_durable(1).unwrap_err();
                matches!(p.outcome(1, e), Error::CommitUnknown(_))
            })
        };
        progress.fail_waiters(io::ErrorKind::Other, "another failure".into());
        let unknown = committer.join().unwrap();
        writer.join().unwrap();
        assert!(unknown || !written.load(Ordering::SeqCst));
    });
}
