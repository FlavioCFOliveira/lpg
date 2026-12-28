//! A database and a dump that the released version 0.1.0 wrote, in format
//! version 4 (rmp #556).

use super::tests::{CAP, read_control, sink, write_sectors};
use super::*;
use crate::query::exec::tests::support::rows;
use crate::storage::FsStorage;
use crate::storage::btree::with_eager_freeze;
use crate::storage::engine::Engine;
use crate::storage::fault::{Crash, FaultStorage};
use crate::storage::page::PageType;
use crate::test_support::{no_flush, test_dirs};

/// What the fixtures `format4.bin` and `format4.dump` hold, written through
/// `e`: numbers at the ends of the types of 0.1.0 under a range index and a
/// unique constraint, a value of every other type, edges with a self-loop and
/// parallel ones, changed and deleted elements, and a graph of a closed type,
/// one of whose edge types is written with its arrow to the left.
fn fill_format_4(e: &Engine) {
    use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
    use crate::index::{Entity, SchemaKind};

    let label = e.token(TokenKind::Label, "N").unwrap();
    let key = |name| e.token(TokenKind::PropertyKey, name).unwrap();
    e.create_constraint(
        DEFAULT_GRAPH_ID,
        SchemaKind::Unique,
        Entity::Node,
        label,
        &[key("k")],
    )
    .unwrap();
    let ix = e
        .create_index(
            DEFAULT_GRAPH_ID,
            SchemaKind::Range,
            Entity::Node,
            label,
            &[key("v")],
        )
        .unwrap();
    e.wait_index(ix).unwrap();
    let numbers = [
        "0",
        "-1",
        "7",
        "9223372036854775807",
        "-9223372036854775808",
        "9007199254740993",
        "0E0",
        "7E0",
        "1.5E0",
        "-0.1E0",
        "9007199254740992E0",
        "1.7976931348623157E308",
        "5E-324",
        "9223372036854775808E0",
    ];
    for (k, v) in numbers.iter().enumerate() {
        rows(e, &format!("INSERT (:N {{k: {k}, v: {v}}})"));
    }
    rows(
        e,
        "INSERT (a:V {k: 1, b: TRUE, s: 'text', d: DATE '2026-12-25', t: TIME '01:02:03', \
         z: DATETIME '2026-07-01T12:00:00+01:00', p: DURATION 'P1M2DT3S', l: [1, 2, 3], \
         e: []}), (b:V&W {k: 2}), (c:V {k: 3}), (a)-[:R {k: 1}]->(b), (a)-[:R {k: 2}]->(b), \
         (b)-[:R {k: 3}]->(a), (b)-[:S {k: 4}]->(b), (b)-[:R {k: 5}]->(c)",
    );
    rows(e, "MATCH (n:V {k: 1}) SET n.s = 'changed'");
    rows(e, "MATCH (n:V {k: 3}) DETACH DELETE n");
    rows(
        e,
        "CREATE GRAPH TYPE /public/t {(a:A {k INT, x FLOAT, b BOOL}), (b:B&C {k INT, s STRING}), \
         (a)-[:K {k INT}]->(b), (b)<-[:L]-(a)}",
    );
    rows(e, "CREATE GRAPH /public/family TYPED /public/t");
    rows(
        e,
        "USE /public/family INSERT (:A {k: 1, x: 2.5E0})-[:K {k: 2}]->(:B&C {k: 3, s: 's'})",
    );
}

/// The answers a database of [`fill_format_4`] gives.
fn ask_format_4(e: &Engine) -> Vec<Vec<Vec<crate::types::Value>>> {
    use crate::query::exec::tests::support::rows;
    [
        "MATCH (n:N) RETURN n.k AS k, n.v AS v ORDER BY v, k",
        "MATCH (n:N) WHERE n.v = 7 RETURN n.k AS k ORDER BY k",
        "MATCH (n:N) WHERE n.v = 0 RETURN n.k AS k ORDER BY k",
        "MATCH (n:N) WHERE n.v > 9007199254740992 RETURN n.k AS k ORDER BY k",
        "MATCH (n:N) WHERE n.v < 0 RETURN n.k AS k ORDER BY k",
        "MATCH (n:V) RETURN n.k AS k, n.b AS b, n.s AS s, n.d AS d, n.t AS t, n.z AS z, n.p AS p, \
         n.l AS l, n.e AS e ORDER BY k",
        "MATCH (a)-[r:R|S]->(b) RETURN r.k AS k, a.k AS a, b.k AS b ORDER BY k",
        "MATCH (a)<-[r:R|S]-(b) RETURN r.k AS k, a.k AS a, b.k AS b ORDER BY k",
        "MATCH (n:W) RETURN COUNT(*) AS c",
        "USE /public/family MATCH (a:A)-[r:K]->(b:B&C) RETURN a.k AS a, a.x AS x, r.k AS r, \
         b.k AS b, b.s AS s",
    ]
    .iter()
    .map(|q| rows(e, q))
    .collect()
}

/// `CONTROL` and `data-1` of a database that [`fill_format_4`] wrote and closed
/// cleanly with the crate at tag `v0.1.0`, as `format3.bin` holds them.
const FORMAT_4: &[u8] = include_bytes!("format4.bin");

/// The dump of the same database by the same crate.
const DUMP_4: &[u8] = include_bytes!("format4.dump");

/// The answers of the same database written in the current format.
fn wanted() -> Vec<Vec<Vec<crate::types::Value>>> {
    let (_d, fresh) = crate::tx::tests::db();
    fill_format_4(&fresh);
    let want = ask_format_4(&fresh);
    assert!(want.iter().all(|r| !r.is_empty()), "{want:?}");
    want
}

fn check(e: &Engine, want: &[Vec<Vec<crate::types::Value>>], what: &str) {
    assert_eq!(ask_format_4(e), want, "{what}");
    let p = e.check_integrity().unwrap();
    assert!(p.is_empty(), "{what}: {p:?}");
}

/// FR-OPS-011, rmp #556: a database of 0.1.0 is refused by open until it is
/// migrated; then it answers as the same database written now, passes the
/// integrity check, takes undirected edges and wide numbers beside its data,
/// and is backed up and restored, though its data file still names version 4.
#[test]
fn a_database_of_0_1_0_migrates_and_grows() {
    let want = wanted();
    let dir = test_dirs().remove(0);
    let d = dir.path().join("db");
    std::fs::create_dir(&d).unwrap();
    write_sectors(&d, FORMAT_4);
    assert_eq!(read_control(&d).format_version, 4);
    let r = Engine::open(&d, no_flush(), CAP, sink());
    assert!(
        matches!(r, Err(Error::MigrationRequired { found: 4, .. })),
        "{:?}",
        r.err()
    );
    let done = migrate(&d, &FsStorage).unwrap().unwrap();
    assert_eq!((done.from, done.pages), (4, 0));
    let e = Engine::open(&d, no_flush(), CAP, sink()).unwrap();
    check(&e, &want, "migrated");
    rows(
        &e,
        "MATCH (a:N {k: 0}), (b:N {k: 2}) INSERT (b)~[:U {w: 7.0M}]~(a), (:N {k: 99, v: 7.0M})",
    );
    let seven = rows(&e, "MATCH (n:N) WHERE n.v = 7 RETURN n.k AS k ORDER BY k");
    let ints = |ks: &[i64]| -> Vec<Vec<crate::types::Value>> {
        ks.iter()
            .map(|k| vec![crate::types::Value::Int(*k)])
            .collect()
    };
    assert_eq!(seven, ints(&[2, 7, 99]));
    let backup = dir.path().join("backup");
    let restored = dir.path().join("restored");
    std::fs::create_dir(&backup).unwrap();
    std::fs::create_dir(&restored).unwrap();
    e.backup(&backup).unwrap();
    e.close().unwrap();
    crate::ops::restore::restore(&backup, &restored, no_flush(), CAP, sink())
        .unwrap()
        .close()
        .unwrap();
    for d in [&d, &restored] {
        let e = Engine::open(d, no_flush(), CAP, sink()).unwrap();
        let near = rows(&e, "MATCH (a:N {k: 0})~[:U]~(b) RETURN b.k AS k");
        assert_eq!(near, ints(&[2]));
        rows(&e, "MATCH ~[r:U]~ DELETE r");
        rows(&e, "MATCH (n:N {k: 99}) DELETE n");
        check(&e, &want, &d.display().to_string());
        e.close().unwrap();
    }
}

/// rmp #556, TS-28 Crash safety: a crash at any call of the migration leaves
/// the database of 0.1.0, which migrates again, or the migrated one.
#[test]
fn a_crash_while_a_database_of_0_1_0_migrates_loses_nothing() {
    let want = wanted();
    for mode in [
        Crash::DropAll,
        Crash::KeepAll,
        Crash::KeepRandom { seed: 556 },
        Crash::Tear { seed: 556 },
    ] {
        for k in 0.. {
            let dir = test_dirs().remove(0);
            let d = dir.path();
            write_sectors(d, FORMAT_4);
            let fault = FaultStorage::new(Box::new(FsStorage));
            fault.crash_after(k);
            let done = migrate(d, &fault).is_ok();
            fault.crash(mode).unwrap();
            let what = format!("{mode:?}, {k}");
            let again = migrate(d, &FsStorage).unwrap();
            assert!(
                !done || again.is_none(),
                "{what}: the migration had returned"
            );
            let e = Engine::open(d, no_flush(), CAP, sink()).unwrap();
            check(&e, &want, &what);
            e.close().unwrap();
            if done {
                break;
            }
        }
    }
}

/// rmp #556: a dump that 0.1.0 wrote is read into a new database.
#[test]
fn a_dump_of_0_1_0_is_imported() {
    let want = wanted();
    let (d, e) = crate::tx::tests::db();
    let files = d.path().join("x");
    std::fs::create_dir(&files).unwrap();
    std::fs::write(files.join("d"), DUMP_4).unwrap();
    let req = crate::ImportRequest::new(
        crate::Format::Dump,
        crate::ImportTarget::Database,
        &files,
        "d",
        "r",
    );
    crate::ops::bulk::tests::import(&e, &req).unwrap();
    check(&e, &want, "imported");
}

/// rmp #555: a graph of a closed type that 0.1.0 wrote still refuses what the
/// type does not allow, and takes what it does. The edge type `L` is not used:
/// 0.1.0 stored the ends of an arrow to the left the wrong way round (rmp #602).
#[test]
fn a_closed_graph_of_0_1_0_is_enforced() {
    use crate::query::exec::tests::support::error;
    let dir = test_dirs().remove(0);
    let d = dir.path().join("db");
    std::fs::create_dir(&d).unwrap();
    write_sectors(&d, FORMAT_4);
    migrate(&d, &FsStorage).unwrap().unwrap();
    let e = Engine::open(&d, no_flush(), CAP, sink()).unwrap();
    let elements = || {
        let count = |p: &str| {
            let r = rows(
                &e,
                &format!("USE /public/family MATCH {p} RETURN COUNT(*) AS n"),
            );
            match r[0][0] {
                crate::types::Value::Int(n) => n,
                ref v => panic!("{v:?}"),
            }
        };
        (count("(n)"), count("()-[r]->()"))
    };
    assert_eq!(elements(), (2, 1));
    for wrong in [
        "INSERT (:Other)",
        "INSERT (:B {k: 1})",
        "INSERT (:A {k: 'text'})",
        "INSERT (:A {other: 1})",
        "INSERT (:A)-[:M]->(:B&C)",
        "INSERT (:B&C)-[:K]->(:A)",
        "MATCH (a:A) SET a.k = 'text'",
        "MATCH (a:A) SET a:B",
        "MATCH (a:A) REMOVE a:A",
        "MATCH ()-[r:K]->() SET r.k = 'text'",
    ] {
        let err = error(&e, &format!("USE /public/family {wrong}"));
        assert_eq!(err.code(), "G2000", "{wrong}: {err}");
        assert_eq!(elements(), (2, 1), "{wrong}");
    }
    rows(
        &e,
        "USE /public/family INSERT (:A {k: 2, x: 1.5E0, b: TRUE})-[:K]->(:B&C {s: 't'})",
    );
    assert_eq!(elements(), (4, 2));
    e.close().unwrap();
}

/// The bytes of `data-1` in `d` without the three fields that depend on when a
/// page was written: its checksum, checked here; its LSN, a position in the
/// WAL; and the `max_batch` of a free-list trunk, the number of a write batch.
/// The last two depend on how the thread that builds an index is scheduled.
fn timeless(d: &Path) -> Vec<u8> {
    let mut b = std::fs::read(d.join(data_name(1))).unwrap();
    for (n, page) in b.chunks_mut(PAGE_SIZE).enumerate() {
        if page.iter().any(|x| *x != 0) {
            assert!(crate::storage::page::verify(page, n as u64), "page {n}");
            page[..12].fill(0);
            if page[20] == PageType::FreeListTrunk as u8 {
                page[40..48].fill(0);
            }
        }
    }
    b
}

/// rmp #577: a database without the new forms of data has the bytes that 0.1.0
/// writes. The same statements write the same pages ([`timeless`]), byte by
/// byte, once the three known differences are applied to those of 0.1.0: the
/// version stamp, the identifier of the database, and the ends of the edge type
/// whose arrow points to the left, which 0.1.0 stored the wrong way round (rmp
/// #602). `CONTROL` has the same fields but for the version, the identifier and
/// the WAL position of the checkpoint.
///
/// The writes drop the creation stamps that every snapshot sees at each change
/// of a leaf, as 0.1.0 did. Without that, a leaf keeps them until it is full
/// (rmp #500): the same form, with other stamps in it;
/// `kept_stamps_change_nothing_a_database_of_the_old_forms_holds` compares the
/// two.
#[test]
fn a_database_of_the_old_forms_has_the_bytes_of_0_1_0() {
    let dir = test_dirs().remove(0);
    let [old, new] = ["old", "new"].map(|n| dir.path().join(n));
    for d in [&old, &new] {
        std::fs::create_dir(d).unwrap();
    }
    write_sectors(&old, FORMAT_4);
    let e = Engine::create(&new, no_flush(), CAP, crate::test_support::OWNER, sink()).unwrap();
    with_eager_freeze(true, || fill_format_4(&e));
    e.close().unwrap();
    let (was, is) = (read_control(&old), read_control(&new));
    assert_eq!((was.format_version, is.format_version), (4, 5));
    let uuid = is.uuid;
    let same = Control {
        format_version: was.format_version,
        uuid: was.uuid,
        redo_point: was.redo_point,
        ..is
    };
    assert_eq!(format!("{same:?}"), format!("{was:?}"));

    let (mut a, b) = (timeless(&old), timeless(&new));
    let mut change = |page: usize, at: usize, from: &[u8], to: &[u8]| {
        let field = &mut a[page * PAGE_SIZE + at..][..from.len()];
        assert_eq!(field, from, "page {page}, byte {at}");
        field.copy_from_slice(to);
    };
    change(0, 32, &4u32.to_le_bytes(), &5u32.to_le_bytes());
    change(0, 80, &was.uuid, &uuid);
    // The label `L`, then the places of its source and destination.
    change(2, 277, b"\x01L\x01\x00", b"\x01L\x00\x01");
    assert_eq!(a.len(), b.len());
    let differ: Vec<usize> = (0..a.len()).filter(|i| a[*i] != b[*i]).take(40).collect();
    assert!(differ.is_empty(), "the first bytes that differ: {differ:?}");
}

/// The entries of every tree of `e`, with their values and stamps, by tree
/// identifier and key: no creation stamp at or below the last commit, which
/// reads as none, but for the count of those found.
#[allow(clippy::type_complexity)]
fn entries(e: &Engine) -> (Vec<(u64, Vec<u8>, Vec<u8>, String)>, usize) {
    use crate::storage::btree::{DIRECTORY, Tree, decode_directory_entry};
    let store = e.store();
    let mut trees = vec![DIRECTORY];
    store
        .scan_prefix(DIRECTORY, b"", |k, v| {
            if let (Ok(id), Some((root, _))) = (<[u8; 8]>::try_from(k), decode_directory_entry(v)) {
                trees.push(Tree::new(u64::from_be_bytes(id), root));
            }
            true
        })
        .unwrap();
    let (mut out, mut kept) = (Vec::new(), 0);
    let last = e.wal().published();
    for t in trees {
        store
            .scan_prefix_all(t, b"", |k, v, mut st| {
                if st.created != 0 && st.created <= last {
                    (st.created, kept) = (0, kept + 1);
                }
                out.push((t.id(), k.to_vec(), v.to_vec(), format!("{st:?}")));
                true
            })
            .unwrap();
    }
    (out, kept)
}

/// rmp #500: a database whose leaves keep their creation stamps until they are
/// full holds what one that drops them at every change of a leaf does, as 0.1.0
/// did: the same entries, values and delete stamps in every tree, the same
/// answers, and the same dump, byte for byte.
#[test]
fn kept_stamps_change_nothing_a_database_of_the_old_forms_holds() {
    let dir = test_dirs().remove(0);
    let mut seen = Vec::new();
    for eager in [false, true] {
        let d = dir.path().join(format!("db-{eager}"));
        std::fs::create_dir(&d).unwrap();
        let e = Engine::create(&d, no_flush(), CAP, crate::test_support::OWNER, sink()).unwrap();
        crate::tx::tests::pause_gc(&e);
        with_eager_freeze(eager, || {
            fill_format_4(&e);
            crate::tx::gc::pass(e.core()).unwrap();
        });
        // The close writes the statistics too.
        e.close().unwrap();
        let e = Engine::open(&d, no_flush(), CAP, sink()).unwrap();
        crate::tx::tests::pause_gc(&e);
        let p = e.check_integrity().unwrap();
        assert!(p.is_empty(), "eager {eager}: {p:?}");
        let files = dir.path().join(format!("dump-{eager}"));
        std::fs::create_dir(&files).unwrap();
        crate::ops::bulk::export::stored(
            &e,
            crate::ops::bulk::export::Stored::Database,
            crate::Format::Dump,
            &files,
            &["d"],
            &crate::ops::bulk::tests::allow,
        )
        .unwrap();
        let dump = std::fs::read(files.join("d")).unwrap();
        seen.push((entries(&e), ask_format_4(&e), dump));
        e.close().unwrap();
    }
    let (kept, dropped) = (&seen[0], &seen[1]);
    assert!(kept.0.1 > dropped.0.1, "no stamp was kept");
    assert_eq!(kept.0.0.len(), dropped.0.0.len());
    for (a, b) in kept.0.0.iter().zip(&dropped.0.0) {
        assert_eq!(a, b);
    }
    assert_eq!(kept.1, dropped.1);
    assert!(kept.2 == dropped.2, "the dumps differ");
}
