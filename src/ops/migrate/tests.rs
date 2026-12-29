use crate::sync::Arc;
use std::collections::BTreeMap;

use super::*;
use crate::obs::recording::RecordingSink;
use crate::ops::backup::tests::entries;
use crate::storage::btree::{Tree, Write};
use crate::storage::engine::Engine;
use crate::storage::fault::{Call, FaultStorage};
use crate::storage::page;
use crate::storage::{FsStorage, Storage};
use crate::test_support::{no_flush, snapshot, test_dirs};
use crate::tx::commit::Ids;

pub(super) const CAP: u64 = 32 << 20;

pub(crate) use super::format0::{TEST_FORMATS, convert0};

/// Rewrites the cleanly closed current-format database at `dir` in format
/// 0 ([`super::format0::downgrade`]).
pub(crate) fn downgrade_to_format_0(dir: &Path) {
    super::format0::downgrade(dir, &FsStorage).unwrap();
}

pub(super) fn sink() -> Arc<RecordingSink> {
    Arc::new(RecordingSink::default())
}

/// A cleanly closed current-format database of one tree with 2 000 entries over
/// several pages, its tree, entries and authoritative `CONTROL` record.
pub(crate) fn closed_database(
    dir: &Path,
    storage: Arc<dyn Storage>,
) -> (Tree, BTreeMap<Vec<u8>, Vec<u8>>, Control) {
    let e = Engine::create(dir, storage, CAP, crate::test_support::OWNER, sink()).unwrap();
    let tree = e.create_trees(1).unwrap()[0];
    let keys: Vec<[u8; 4]> = (0..2_000u32).map(u32::to_be_bytes).collect();
    for (n, chunk) in keys.chunks(400).enumerate() {
        let batch: Vec<Write<'_>> = chunk
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: Some(&[3; 200]),
                stamp: 0,
            })
            .collect();
        e.commit(
            &batch,
            Ids {
                next_element_id: 10 * n as u64 + 7,
                next_catalog_id: 3,
                next_token_id: 4,
            },
        )
        .unwrap();
    }
    let m = entries(&e, tree);
    e.close().unwrap();
    let c = read_control(dir);
    (tree, m, c)
}

pub(super) fn read_control(dir: &Path) -> Control {
    let f = FsStorage.open(&dir.join(CONTROL)).unwrap();
    *ControlSlots::open(f, Arc::default(), &NullSink)
        .unwrap()
        .current()
}

/// rmp #19: a cleanly closed N-1 database migrates and then opens at the
/// same location in format N, with the same counters and tree contents;
/// the old generation's files are gone.
#[test]
fn a_cleanly_closed_older_database_migrates_and_opens_unchanged() {
    let dir = test_dirs().remove(0);
    let (tree, m, before) = closed_database(dir.path(), no_flush());
    downgrade_to_format_0(dir.path());
    let r = Engine::open(dir.path(), no_flush(), CAP, sink());
    assert!(
        matches!(r, Err(Error::MigrationRequired { found: 0, .. })),
        "{:?}",
        r.err()
    );
    let done = migrate_with(dir.path(), &FsStorage, &TEST_FORMATS)
        .unwrap()
        .unwrap();
    assert_eq!((done.from, done.generation), (0, 2));
    let after = read_control(dir.path());
    assert_eq!(
        after,
        Control {
            format_version: FORMAT_VERSION,
            generation: 2,
            ..before
        }
    );
    let names = FsStorage.list(dir.path()).unwrap();
    assert!(!names.iter().any(|n| n == "data-1"), "{names:?}");
    let e = Engine::open(dir.path(), no_flush(), CAP, sink()).unwrap();
    assert!(entries(&e, tree) == m);
    let c = e.store().lock().log_ref().counters;
    assert_eq!(
        (
            c.commit_ts,
            c.next_element_id,
            c.next_catalog_id,
            c.next_token_id
        ),
        (
            before.commit_ts,
            before.next_element_id,
            before.next_catalog_id,
            before.next_token_id
        )
    );
    let r = e.store().check().unwrap();
    assert!(r.is_ok(), "{:?}", r.problems);
    e.close().unwrap();
    // Already current: nothing to do, also for this crate's own formats.
    assert!(
        migrate_with(dir.path(), &FsStorage, &TEST_FORMATS)
            .unwrap()
            .is_none()
    );
    assert!(migrate(dir.path(), &FsStorage).unwrap().is_none());
}

/// rmp #19, TS-28 step 3: with free space below what the migration writes,
/// it fails before any write, and every byte of every file is unchanged.
#[test]
fn too_little_space_fails_before_any_write() {
    let dir = test_dirs().remove(0);
    closed_database(dir.path(), no_flush());
    downgrade_to_format_0(dir.path());
    let before = snapshot(dir.path());
    let fault = FaultStorage::new(Box::new(FsStorage));
    fault.set_space(64 << 20);
    let r = migrate_with(dir.path(), &fault, &TEST_FORMATS);
    assert!(r.as_ref().is_err_and(Error::is_no_space), "{:?}", r.err());
    let writes = fault.calls().into_iter().filter(|c| {
        matches!(
            c,
            Call::WriteAt { .. }
                | Call::Create(_)
                | Call::Remove(_)
                | Call::Rename(..)
                | Call::Reserve { .. }
        )
    });
    assert_eq!(writes.count(), 0);
    assert!(snapshot(dir.path()) == before);
}

/// rmp #19, TS-28 step 1: an open database is not migrated.
#[test]
fn an_open_database_is_not_migrated() {
    let dir = test_dirs().remove(0);
    let e = Engine::create(
        dir.path(),
        no_flush(),
        CAP,
        crate::test_support::OWNER,
        sink(),
    )
    .unwrap();
    let r = migrate_with(dir.path(), &FsStorage, &TEST_FORMATS);
    assert!(matches!(r, Err(Error::Locked)), "{:?}", r.err());
    drop(e);
}

/// rmp #19, TS-28 step 2: a database without a clean shutdown is not
/// migrated, and the message names the crate version that wrote it.
#[test]
fn a_database_without_a_clean_shutdown_names_the_previous_crate_version() {
    let dir = test_dirs().remove(0);
    closed_database(dir.path(), no_flush());
    downgrade_to_format_0(dir.path());
    crate::storage::control::tests::patch_slot(&dir.path().join(CONTROL), 0, |c| {
        c.clean_shutdown = false;
    });
    crate::storage::control::tests::patch_slot(&dir.path().join(CONTROL), 1, |c| {
        c.clean_shutdown = false;
    });
    let before = snapshot(dir.path());
    let r = migrate_with(dir.path(), &FsStorage, &TEST_FORMATS);
    let e = r.expect_err("not migrated");
    assert!(matches!(e, Error::NotCleanlyClosed { .. }), "{e:?}");
    assert!(e.to_string().contains("0.0.9-test"), "{e}");
    assert!(snapshot(dir.path()) == before);
}

/// rmp #19, FR-OPS-012: a format two versions older names the intermediate
/// crate version; a newer format is refused (FR-OPS-013). The formats of a
/// crate whose format is 2 are simulated: it migrates from 1 only.
#[test]
fn a_format_two_versions_older_names_the_intermediate_crate_version() {
    const FUTURE: Formats = Formats {
        current: 2,
        steps: &[Step {
            from: 1,
            stamp_only: false,
            verify: page::verify,
            convert: convert0,
        }],
        crate_versions: &[(0, "0.0.9-test"), (1, "0.1.0"), (2, "0.2.0")],
    };
    let dir = test_dirs().remove(0);
    closed_database(dir.path(), no_flush());
    downgrade_to_format_0(dir.path());
    let before = snapshot(dir.path());
    let e = migrate_with(dir.path(), &FsStorage, &FUTURE).expect_err("refused");
    assert!(
        matches!(
            e,
            Error::MigrationPath {
                found: 0,
                crate_version: Some("0.1.0")
            }
        ),
        "{e:?}"
    );
    assert!(e.to_string().contains("0.1.0"), "{e}");
    let past = Formats {
        current: 0,
        steps: &[],
        crate_versions: &[],
    };
    let dir2 = test_dirs().remove(0);
    closed_database(dir2.path(), no_flush());
    let r = migrate_with(dir2.path(), &FsStorage, &past);
    assert!(
        matches!(
            r,
            Err(Error::NewerFormat {
                found: FORMAT_VERSION,
                supported: 0
            })
        ),
        "{:?}",
        r.err()
    );
    assert!(snapshot(dir.path()) == before);
}

/// [`crate::test_support::NoFlush`] on a device of `cap` bytes:
/// `available_space` is `cap` less the lengths of the files in the
/// directory, so removing a file gives its space back, as on a file system.
/// The empty `tmp/` folder (TS-05) counts nothing.
struct Device {
    cap: u64,
}

impl Device {
    fn used(dir: &Path) -> u64 {
        FsStorage
            .list(dir)
            .unwrap()
            .iter()
            .filter(|n| !dir.join(n).is_dir())
            .map(|n| FsStorage.open(&dir.join(n)).unwrap().len().unwrap())
            .sum()
    }
}

impl Storage for Device {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        crate::test_support::NoFlush.open(path)
    }
    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        crate::test_support::NoFlush.create(path)
    }
    fn remove(&self, path: &Path) -> io::Result<()> {
        crate::test_support::NoFlush.remove(path)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        crate::test_support::NoFlush.rename(from, to)
    }
    fn list(&self, dir: &Path) -> io::Result<Vec<std::ffi::OsString>> {
        crate::test_support::NoFlush.list(dir)
    }
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        crate::test_support::NoFlush.create_dir(path)
    }
    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        crate::test_support::NoFlush.sync_dir(dir)
    }
    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn crate::storage::StorageLock>> {
        crate::test_support::NoFlush.try_lock(path)
    }
    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        Ok(self.cap.saturating_sub(Device::used(dir)))
    }
}

/// Audit finding 10 (2026-10-03), TS-28 step 3: the files an interrupted
/// migration left (here a full-size `data-2`) are removed before the space
/// check, so their space counts as available. On a device that holds the
/// database, the leftover and exactly what the migration writes, but not
/// the leftover and that, the migration succeeds; checked before the
/// removal, it would fail with ENOSPC.
#[test]
fn audit_the_leftovers_of_an_interrupted_migration_are_removed_before_the_space_check() {
    let dir = test_dirs().remove(0);
    let d = dir.path();
    let (tree, m, _) = closed_database(d, no_flush());
    downgrade_to_format_0(d);
    let without = Device::used(d);
    let data_len = FsStorage
        .open(&d.join(data_name(1)))
        .unwrap()
        .len()
        .unwrap();
    let wal: u64 = FsStorage
        .list(d)
        .unwrap()
        .iter()
        .filter(|n| parse_segment_name(n).is_some())
        .map(|n| FsStorage.open(&d.join(n)).unwrap().len().unwrap())
        .sum();
    // What an interrupted migration leaves: `data-2` at full length
    // (sparse, so it takes no space on the drive).
    FsStorage
        .create(&d.join(data_name(2)))
        .unwrap()
        .set_len(data_len)
        .unwrap();
    let device = Device {
        cap: without + data_len + wal,
    };
    assert!(
        device.available_space(d).unwrap() < data_len + wal,
        "precondition: with the leftover counted, the space check fails"
    );
    migrate_with(d, &device, &TEST_FORMATS)
        .unwrap()
        .expect("migrated");
    let e = Engine::open(d, no_flush(), CAP, sink()).unwrap();
    assert!(entries(&e, tree) == m);
}

/// rmp #451, rmp #489: a database of format version 3 whose records hold
/// durations in the two forms of format version 2, as one migrated from
/// that version does, opens after its migration with the same durations,
/// answers and order, found by the same index and unique constraint; what
/// is written next has all four components.
#[test]
fn a_format_3_database_keeps_the_durations_of_format_2() {
    use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
    use crate::index::{Entity, SchemaKind};
    use crate::query::exec::tests::support::{error, rows};
    use crate::types::record;

    let (d, e) = crate::tx::tests::db();
    let of = |name| e.token(TokenKind::Label, name).unwrap();
    let key = e.token(TokenKind::PropertyKey, "d").unwrap();
    let ix = e
        .create_index(
            DEFAULT_GRAPH_ID,
            SchemaKind::Range,
            Entity::Node,
            of("T"),
            &[key],
        )
        .unwrap();
    e.wait_index(ix).unwrap();
    e.create_constraint(
        DEFAULT_GRAPH_ID,
        SchemaKind::Unique,
        Entity::Node,
        of("U"),
        &[key],
    )
    .unwrap();
    // What version 2 stored for `P1D` is `PT24H`.
    let texts = [
        "PT24H",
        "PT0S",
        "P1M",
        "PT720H",
        "P1Y",
        "PT-24H",
        "P-1M",
        "PT0.5S",
        "PT-0.5S",
        "PT26H3M4.5S",
        "P90001M",
        "PT23H59M59.999999999S",
    ];
    record::with_format_2(|| {
        for (k, t) in texts.iter().enumerate() {
            rows(&e, &format!("INSERT (:T {{k: {k}, d: DURATION '{t}'}})"));
        }
        rows(
            &e,
            "INSERT (:U {d: DURATION 'PT24H'}), (:U {d: DURATION 'P1M'})",
        );
    });
    let ask = |e: &Engine| -> Vec<Vec<Vec<crate::types::Value>>> {
        let mut out = vec![
            rows(e, "MATCH (n:T) RETURN n.k AS k, n.d AS d ORDER BY k"),
            rows(e, "MATCH (n:T) RETURN n.k AS k, n.d AS d ORDER BY d"),
            rows(
                e,
                "MATCH (n:T) RETURN DATE '2020-01-31' + n.d AS x, n.k AS k ORDER BY k",
            ),
        ];
        for t in texts {
            let seek = format!("MATCH (n:T) WHERE n.d = DURATION '{t}' RETURN n.k AS k");
            out.push(rows(e, &seek));
        }
        out
    };
    let before = ask(&e);
    assert!(before[3..].iter().all(|r| r.len() == 1), "{before:?}");
    // The records written have the forms of version 2.
    let stored = |e: &Engine, form: &[u8]| {
        let mut tx = e.begin(crate::tx::Isolation::Snapshot).unwrap();
        let nodes = tx.graph(DEFAULT_GRAPH_ID).unwrap().nodes;
        let mut n = 0;
        tx.scan_prefix(nodes, b"", |_, v| {
            // A one-byte key follows the header byte (TS-21).
            let found = |w: &[u8]| w[0] == form[0] && w[2..] == form[1..];
            n += usize::from(v.windows(form.len() + 1).any(found));
            true
        })
        .unwrap();
        n
    };
    let months = crate::types::duration::tests::dur(90_001, 0, 0, 0);
    let mut old = Vec::new();
    record::with_format_2(|| record::encode_value(&months, &mut old)).unwrap();
    assert_eq!(stored(&e, &old), 1, "a record of version 2");
    e.close().unwrap();

    super::format0::downgrade_to_3(d.path(), &FsStorage).unwrap();
    refused_as_format_3(d.path());
    migrate_from_3(d.path());
    assert!(migrate(d.path(), &FsStorage).unwrap().is_none());

    let e = Engine::open(d.path(), no_flush(), CAP, sink()).unwrap();
    assert_eq!(ask(&e), before);
    assert_eq!(stored(&e, &old), 1, "no record is rewritten");
    // A range keeps the equal values alone, whatever the index holds.
    for (range, want) in [("<= DURATION 'PT24H'", 1), (">= DURATION 'P1D'", 0)] {
        let q = format!("MATCH (n:T) WHERE n.d {range} RETURN n.k AS k");
        assert_eq!(rows(&e, &q).len(), want, "{q}");
    }
    let twice = error(&e, "INSERT (:U {d: DURATION 'PT86400S'})");
    assert_eq!(twice.code(), "22N79");
    rows(
        &e,
        "INSERT (:U {d: DURATION 'P1D'}), (:U {d: DURATION 'P1M1D'})",
    );
    assert_eq!(
        rows(&e, "MATCH (n:U {d: DURATION 'P1M1D'}) RETURN n.d AS d").len(),
        1
    );
    let r = e.store().check().unwrap();
    assert!(r.is_ok(), "{:?}", r.problems);
    e.close().unwrap();
}

/// The formats of crate version 0.1.0: version 4, with its step from version
/// 3, which copies the database and writes its UUID into page 0. No released
/// version wrote version 3; a version-3 database comes here through 0.1.0.
const FORMATS_0_1_0: Formats = Formats {
    current: 4,
    steps: &[Step {
        from: 3,
        stamp_only: false,
        verify: page::verify,
        convert: |_, _| {},
    }],
    crate_versions: &[(4, "0.1.0")],
};

/// FR-OPS-012: the version-3 database at `d` is not opened, and not migrated
/// by this crate, which names the version that does; no file changes.
fn refused_as_format_3(d: &Path) {
    let files = snapshot(d);
    let r = Engine::open(d, no_flush(), CAP, sink());
    assert!(
        matches!(
            r,
            Err(Error::MigrationRequired {
                found: 3,
                required: FORMAT_VERSION
            })
        ),
        "{:?}",
        r.err()
    );
    let r = migrate(d, &FsStorage);
    assert!(
        matches!(
            r,
            Err(Error::MigrationPath {
                found: 3,
                crate_version: Some("0.1.0")
            })
        ),
        "{r:?}"
    );
    assert!(snapshot(d) == files, "a refusal changed a file");
}

/// Migrates the version-3 database at `d` to version 4, as 0.1.0 does, and
/// from there to the current version, which copies nothing.
fn migrate_from_3(d: &Path) {
    let done = migrate_with(d, &FsStorage, &FORMATS_0_1_0)
        .unwrap()
        .unwrap();
    assert_eq!((done.from, done.generation), (3, 2));
    let done = migrate(d, &FsStorage).unwrap().unwrap();
    assert_eq!((done.from, done.generation, done.pages), (4, 2, 0));
}

/// What the fixture `format3.bin` holds, written through `e`: an index and
/// a unique constraint, durations in the two forms of format version 2 (as
/// a database migrated from it holds them) and in the form of version 3,
/// nodes and edges of the default graph and of a second one, a value on
/// overflow pages, and changed and deleted elements.
fn fill_format_3(e: &Engine) {
    use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
    use crate::index::{Entity, SchemaKind};
    use crate::query::exec::tests::support::rows;

    let label = |name| e.token(TokenKind::Label, name).unwrap();
    let key = e.token(TokenKind::PropertyKey, "d").unwrap();
    let ix = e
        .create_index(
            DEFAULT_GRAPH_ID,
            SchemaKind::Range,
            Entity::Node,
            label("T"),
            &[key],
        )
        .unwrap();
    e.wait_index(ix).unwrap();
    e.create_constraint(
        DEFAULT_GRAPH_ID,
        SchemaKind::Unique,
        Entity::Node,
        label("U"),
        &[key],
    )
    .unwrap();
    crate::types::record::with_format_2(|| {
        for (k, t) in ["PT24H", "P1M", "PT0.5S", "P-1M"].iter().enumerate() {
            rows(e, &format!("INSERT (:T {{k: {k}, d: DURATION '{t}'}})"));
        }
        rows(e, "INSERT (:U {d: DURATION 'P1M'})");
    });
    rows(e, "INSERT (:T {k: 4, d: DURATION 'P1M2DT3S'})");
    let long = "lpg ".repeat(3_000);
    rows(
        e,
        &format!(
            "INSERT (a:P {{name: 'a', text: '{long}'}})-[:K {{w: 1.5E0}}]->(b:P {{name: 'b'}}), \
             (b)-[:K {{w: 2.5E0}}]->(c:P {{name: 'c', gone: TRUE}})"
        ),
    );
    rows(
        e,
        "MATCH (n:P {name: 'b'}) SET n.name = 'B', n.born = DATE '2026-12-23'",
    );
    rows(e, "MATCH (n:P {name: 'c'}) DETACH DELETE n");
    rows(e, "CREATE GRAPH other ANY");
    rows(e, "USE other INSERT (:S {k: 1})-[:R]->(:S {k: 2})");
}

/// The answers a database of [`fill_format_3`] gives.
fn ask_format_3(e: &Engine) -> Vec<Vec<Vec<crate::types::Value>>> {
    use crate::query::exec::tests::support::rows;
    [
        "MATCH (n:T) RETURN n.k AS k, n.d AS d ORDER BY d, k",
        "MATCH (n:T) WHERE n.d = DURATION 'PT24H' RETURN n.k AS k",
        "MATCH (n:T) WHERE n.d = DURATION 'P1M2DT3S' RETURN n.k AS k",
        "MATCH (n:U) RETURN n.d AS d",
        "MATCH (a:P) RETURN a.name AS n, a.text AS t, a.born AS born ORDER BY n",
        "MATCH (a:P)-[r:K]->(b:P) RETURN a.name AS x, r.w AS w, b.name AS y",
        "MATCH (n) RETURN COUNT(*) AS c",
        "USE other MATCH (a:S)-[:R]->(b:S) RETURN a.k AS x, b.k AS y",
    ]
    .iter()
    .map(|q| rows(e, q))
    .collect()
}

/// `CONTROL` and `data-1` of a database that [`fill_format_3`] wrote and
/// closed cleanly with this crate at commit `fbc587a`, the last one of
/// format version 3: each 512-byte sector that is not all zero, as the
/// file (0 `CONTROL`, 1 `data-1`), the sector's number (4 bytes) and its
/// bytes. Its WAL is left out: a cleanly closed database needs none
/// (TS-13 step 4), and migration reads only the lengths of the segments.
const FORMAT_3: &[u8] = include_bytes!("format3.bin");

/// Writes the database of [`FORMAT_3`] to `dir`.
fn write_format_3(dir: &Path) {
    write_sectors(dir, FORMAT_3);
}

/// Writes the files of the database whose sectors `fixture` holds, in the form
/// of [`FORMAT_3`], to `dir`.
pub(super) fn write_sectors(dir: &Path, fixture: &[u8]) {
    let files = [
        (CONTROL.to_owned(), 8_192),
        (data_name(1), 64 << 20),
        (LOCK.to_owned(), 0),
    ]
    .map(|(name, len)| {
        let f = FsStorage.create(&dir.join(name)).unwrap();
        f.set_len(len).unwrap();
        f
    });
    let (sectors, rest) = fixture.as_chunks::<517>();
    assert!(rest.is_empty());
    for s in sectors {
        let n = u32::from_le_bytes(s[1..5].try_into().unwrap());
        files[usize::from(s[0])]
            .write_at(&s[5..], u64::from(n) * 512)
            .unwrap();
    }
}

/// rmp #489, FR-OPS-011: a database that the last crate of format version 3
/// wrote is refused by open and by migration with nothing changed; migrated
/// through 0.1.0, its data file names its database, and it answers as the same
/// database written in the current format.
#[test]
fn a_database_written_in_format_3_migrates_to_the_current_format() {
    let dir = test_dirs().remove(0);
    let d = dir.path();
    write_format_3(d);
    let before = read_control(d);
    assert_eq!((before.format_version, before.generation), (3, 1));
    refused_as_format_3(d);
    migrate_from_3(d);
    let after = read_control(d);
    assert_eq!(
        after,
        Control {
            format_version: FORMAT_VERSION,
            generation: 2,
            ..before
        }
    );
    let mut page0 = vec![0; PAGE_SIZE];
    let f = FsStorage.open(&d.join(data_name(2))).unwrap();
    f.read_at(&mut page0, 0).unwrap();
    assert_eq!(Header::decode(&page0).unwrap().uuid, before.uuid);

    let (_fresh_dir, fresh) = crate::tx::tests::db();
    fill_format_3(&fresh);
    let want = ask_format_3(&fresh);
    assert!(want.iter().all(|r| !r.is_empty()), "{want:?}");
    for _ in 0..2 {
        let e = Engine::open(d, no_flush(), CAP, sink()).unwrap();
        assert!(ask_format_3(&e) == want);
        let r = e.store().check().unwrap();
        assert!(r.is_ok(), "{:?}", r.problems);
        e.close().unwrap();
    }
}

/// rmp #489, rmp #556, TS-28 Crash safety: a crash at any point of either
/// migration, from format version 3 as 0.1.0 does it and from version 4, leaves
/// the old database, which migrates again, or the new one.
#[test]
fn a_crash_at_any_point_of_a_migration_loses_nothing() {
    use crate::storage::fault::Crash;
    let (_fresh_dir, fresh) = crate::tx::tests::db();
    fill_format_3(&fresh);
    let want = ask_format_3(&fresh);
    let modes = [
        Crash::DropAll,
        Crash::KeepAll,
        Crash::KeepRandom { seed: 489 },
        Crash::Tear { seed: 489 },
    ];
    for (from, formats) in [(3, &FORMATS_0_1_0), (4, &FORMATS)] {
        for mode in modes {
            let (mut old, mut new) = (0, 0);
            for k in 0.. {
                let dir = test_dirs().remove(0);
                let d = dir.path();
                write_format_3(d);
                if from == 4 {
                    migrate_with(d, &FsStorage, &FORMATS_0_1_0).unwrap();
                }
                let fault = FaultStorage::new(Box::new(FsStorage));
                fault.crash_after(k);
                let done = migrate_with(d, &fault, formats).is_ok();
                fault.crash(mode).unwrap();
                let what = format!("from {from}, {mode:?}, {k}");
                let found = read_control(d).format_version;
                if found == from {
                    assert!(!done, "{what}: the migration had returned");
                    old += 1;
                    migrate_with(d, &FsStorage, formats)
                        .unwrap()
                        .expect("migrated");
                } else {
                    assert_eq!(found, from + 1, "{what}");
                    new += 1;
                }
                if from == 3 {
                    migrate(d, &FsStorage).unwrap().expect("migrated");
                }
                let e = Engine::open(d, no_flush(), CAP, sink())
                    .unwrap_or_else(|e| panic!("{what}: {e}"));
                assert!(ask_format_3(&e) == want, "{what}");
                let r = e.store().check().unwrap();
                assert!(r.is_ok(), "{what}: {:?}", r.problems);
                e.close().unwrap();
                if done {
                    break;
                }
            }
            // The step from version 4 is one write and its sync.
            let least = if from == 3 { 4 } else { 1 };
            assert!(
                old >= least && new > 0,
                "{from} {mode:?}: {old} old, {new} new"
            );
        }
    }
}
