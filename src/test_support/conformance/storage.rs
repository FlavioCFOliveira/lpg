//! `storage_conformance!`: the documented contract of [`Storage`] and
//! [`StorageFile`] (`src/storage/mod.rs`), one suite for every
//! implementation and wrapper (TS-30 Conformance suites; rmp #104).
//!
//! As Lucene's `BaseDirectoryTestCase` holds one test method per
//! behaviour of a `Directory` and each implementation's test class only
//! says how to make one (Lucene @ `3d903e3`, Apache-2.0,
//! `lucene/test-framework/src/java/org/apache/lucene/tests/store/BaseDirectoryTestCase.java`,
//! `getDirectory`), each function here checks one behaviour on the
//! storage a factory returns, and `storage_conformance!(name, factory)`
//! makes one `lpg_test!` of each in module `name`. The behaviours are the
//! error kinds, sorted `list`, short reads only at the end of a file,
//! `set_len` zero-extension, `reserve`, `rename` replacing,
//! `rename_noreplace` refusing atomically, `try_lock` exclusivity,
//! `create_dir`, `available_space` and the syncs; then seeded sequences
//! of operations are checked against an in-memory model of the files
//! ([`seeded_operations_match_a_model`]), as Lucene's
//! `testRandomOperations`-style tests drive a directory with random calls.
//! A write past the end of a file is checked to leave zeros before it, as
//! POSIX `pwrite` does on every file system the crate runs on.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use rand::RngExt;

use crate::storage::{Storage, StorageFile};
use crate::sync::Arc;
use crate::test_support::TestContext;

/// What makes the storage under test.
pub(crate) type Factory = dyn Fn(&mut TestContext) -> Arc<dyn Storage>;

/// One behaviour of the suite.
pub(crate) type Behaviour = fn(&mut TestContext, &Factory);

/// A new empty directory for one behaviour, under the test's directory.
fn dir(ctx: &mut TestContext) -> PathBuf {
    ctx.life.next_db += 1;
    let n = ctx.life.next_db;
    let d = ctx.temp_dir().join(format!("storage-{n}"));
    std::fs::create_dir(&d).unwrap_or_else(|e| panic!("create {}: {e}", d.display()));
    d
}

fn kind<T>(r: io::Result<T>) -> Option<ErrorKind> {
    r.err().map(|e| e.kind())
}

/// All the bytes of `f`.
fn read_all(f: &dyn StorageFile) -> Vec<u8> {
    let len = f.len().expect("len") as usize;
    let mut b = vec![0xA5; len + 7];
    let n = f.read_at(&mut b, 0).expect("read");
    assert_eq!(n, len, "a read of the whole file returns its length");
    b.truncate(n);
    b
}

fn file_with(s: &dyn Storage, path: &Path, bytes: &[u8]) -> Box<dyn StorageFile> {
    let f = s.create(path).expect("create");
    f.write_at(bytes, 0).expect("write");
    f
}

/// `open` of a missing file fails with `NotFound`.
pub(crate) fn open_missing_fails_not_found(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    assert_eq!(kind(s.open(&d.join("missing"))), Some(ErrorKind::NotFound));
}

/// `create` of an existing file fails with `AlreadyExists` and leaves it
/// as it was.
pub(crate) fn create_fails_on_an_existing_file(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    let p = d.join("f");
    drop(file_with(&*s, &p, b"kept"));
    assert_eq!(kind(s.create(&p)), Some(ErrorKind::AlreadyExists));
    assert_eq!(read_all(&*s.open(&p).unwrap()), b"kept");
}

/// `remove` of a missing file fails with `NotFound`; a removed file can
/// no longer be opened and is not listed.
pub(crate) fn remove_takes_the_name_away(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    assert_eq!(
        kind(s.remove(&d.join("missing"))),
        Some(ErrorKind::NotFound)
    );
    drop(s.create(&d.join("a")).unwrap());
    drop(s.create(&d.join("b")).unwrap());
    s.remove(&d.join("a")).unwrap();
    assert_eq!(kind(s.open(&d.join("a"))), Some(ErrorKind::NotFound));
    assert_eq!(s.list(&d).unwrap(), ["b"]);
}

/// `list` returns the names, sorted by their bytes.
pub(crate) fn list_is_sorted(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    let pool = [
        "b", "a", "B", "A", "0", "a.tmp", "aa", "z9", "é", "_", "~x", "ab", "Z", "a-1",
    ];
    let mut names: Vec<&str> = pool
        .iter()
        .copied()
        .filter(|_| ctx.next_in(0..3) > 0)
        .collect();
    ctx.shuffle(&mut names);
    for n in &names {
        drop(s.create(&d.join(n)).unwrap());
    }
    let mut want: Vec<std::ffi::OsString> = names.iter().map(Into::into).collect();
    want.sort();
    assert_eq!(s.list(&d).unwrap(), want);
}

/// `read_at` returns fewer bytes than asked only at the end of the file:
/// a full buffer inside it, the rest of the file across its end, nothing
/// at or past it.
pub(crate) fn reads_are_short_only_at_end_of_file(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    let len = ctx.next_in(1..20_000usize);
    let bytes: Vec<u8> = (0..len).map(|_| ctx.rng().random()).collect();
    let file = file_with(&*s, &d.join("f"), &bytes);
    for _ in 0..64 {
        let off = ctx.next_in(0..len + 100);
        let n = ctx.next_in(1..4096usize);
        let mut buf = vec![0u8; n];
        let got = file.read_at(&mut buf, off as u64).unwrap();
        let want = n.min(len.saturating_sub(off));
        assert_eq!(got, want, "read of {n} bytes at {off} of a {len}-byte file");
        if want > 0 {
            assert_eq!(&buf[..got], &bytes[off..off + got]);
        }
    }
}

/// `write_at` writes all its bytes: they read back, the length follows the
/// end of the last write, and a write past the end leaves zeros before it.
pub(crate) fn writes_read_back_and_set_the_length(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    let file = s.create(&d.join("f")).unwrap();
    let mut model: Vec<u8> = Vec::new();
    for _ in 0..32 {
        let off = ctx.next_in(0..30_000usize);
        let n = ctx.next_in(1..3000usize);
        let data: Vec<u8> = (0..n).map(|_| ctx.rng().random()).collect();
        file.write_at(&data, off as u64).unwrap();
        if model.len() < off + n {
            model.resize(off + n, 0);
        }
        model[off..off + n].copy_from_slice(&data);
        assert_eq!(file.len().unwrap(), model.len() as u64);
    }
    assert_eq!(read_all(&*file), model);
}

/// `set_len` truncates, and extends with zeros, also over bytes written
/// before a truncation.
pub(crate) fn set_len_truncates_and_extends_with_zeros(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    let file = file_with(&*s, &d.join("f"), &[0xEE; 5000]);
    file.set_len(1000).unwrap();
    assert_eq!(file.len().unwrap(), 1000);
    file.set_len(9000).unwrap();
    assert_eq!(file.len().unwrap(), 9000);
    let b = read_all(&*file);
    assert!(b[..1000].iter().all(|&x| x == 0xEE));
    assert!(
        b[1000..].iter().all(|&x| x == 0),
        "set_len extends with zeros"
    );
    file.set_len(0).unwrap();
    assert_eq!(file.len().unwrap(), 0);
}

/// `reserve` extends a file to the end of its range with zeros and never
/// shrinks it or changes its bytes.
pub(crate) fn reserve_extends_with_zeros_and_never_shrinks(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    let file = file_with(&*s, &d.join("f"), &[7; 3000]);
    file.reserve(0, 1000).unwrap();
    assert_eq!(file.len().unwrap(), 3000, "reserve never shrinks");
    file.reserve(2000, 14_384).unwrap();
    assert_eq!(file.len().unwrap(), 16_384);
    let b = read_all(&*file);
    assert!(b[..3000].iter().all(|&x| x == 7));
    assert!(
        b[3000..].iter().all(|&x| x == 0),
        "reserve extends with zeros"
    );
    file.write_at(b"x", 16_383).unwrap();
    assert_eq!(file.len().unwrap(), 16_384);
}

/// `rename` moves a file and replaces an existing target.
pub(crate) fn rename_replaces_the_target(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    drop(file_with(&*s, &d.join("a"), b"new"));
    drop(file_with(&*s, &d.join("b"), b"old"));
    s.rename(&d.join("a"), &d.join("b")).unwrap();
    assert_eq!(s.list(&d).unwrap(), ["b"]);
    assert_eq!(read_all(&*s.open(&d.join("b")).unwrap()), b"new");
    s.rename(&d.join("b"), &d.join("c")).unwrap();
    assert_eq!(s.list(&d).unwrap(), ["c"]);
}

/// `rename_noreplace` refuses an existing target with `AlreadyExists` and
/// changes nothing, and moves a file to a free name; an implementation
/// that cannot do it atomically fails every call with `Unsupported` and
/// changes nothing.
pub(crate) fn rename_noreplace_refuses_an_existing_target(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    drop(file_with(&*s, &d.join("a"), b"a"));
    drop(file_with(&*s, &d.join("b"), b"b"));
    let refused = s.rename_noreplace(&d.join("a"), &d.join("b"));
    let unsupported = kind(s.rename_noreplace(&d.join("a"), &d.join("c")));
    match unsupported {
        Some(ErrorKind::Unsupported) => {
            assert_eq!(kind(refused), Some(ErrorKind::Unsupported));
            assert_eq!(s.list(&d).unwrap(), ["a", "b"]);
        }
        None => {
            assert_eq!(kind(refused), Some(ErrorKind::AlreadyExists));
            assert_eq!(s.list(&d).unwrap(), ["b", "c"]);
            assert_eq!(read_all(&*s.open(&d.join("b")).unwrap()), b"b");
            assert_eq!(read_all(&*s.open(&d.join("c")).unwrap()), b"a");
        }
        Some(k) => panic!("rename_noreplace to a free name failed with {k:?}"),
    }
}

/// `try_lock` is exclusive: a second lock fails with `WouldBlock` while
/// the first is held, and succeeds once it is dropped. A missing file
/// cannot be locked.
pub(crate) fn try_lock_is_exclusive(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    let p = d.join("lockfile");
    assert!(s.try_lock(&p).is_err(), "a missing file is not locked");
    drop(s.create(&p).unwrap());
    let held = s.try_lock(&p).unwrap();
    assert_eq!(kind(s.try_lock(&p)), Some(ErrorKind::WouldBlock));
    drop(held);
    drop(s.try_lock(&p).unwrap());
}

/// `create_dir` creates a listed directory that holds files, and fails
/// with `AlreadyExists` on an existing one without touching its files.
pub(crate) fn create_dir_reports_an_existing_directory(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    // `tmp`, the only directory the crate creates (TS-05), which
    // `AssertingStorage` holds to.
    let t = d.join("tmp");
    s.create_dir(&t).unwrap();
    assert_eq!(s.list(&d).unwrap(), ["tmp"]);
    drop(s.create(&t.join("f")).unwrap());
    assert_eq!(kind(s.create_dir(&t)), Some(ErrorKind::AlreadyExists));
    assert_eq!(s.list(&t).unwrap(), ["f"]);
}

/// `sync_data`, `sync_dir` and `available_space` succeed on a healthy
/// storage; data written before a sync reads back after it.
pub(crate) fn syncs_and_available_space_succeed(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    let file = file_with(&*s, &d.join("f"), b"synced");
    file.sync_data().unwrap();
    s.sync_dir(&d).unwrap();
    s.available_space(&d).unwrap();
    assert_eq!(read_all(&*file), b"synced");
}

/// A file's bytes read back through a new handle, and through two
/// handles at once.
pub(crate) fn data_reads_back_through_other_handles(ctx: &mut TestContext, f: &Factory) {
    let (s, d) = (f(ctx), dir(ctx));
    let p = d.join("f");
    drop(file_with(&*s, &p, b"first"));
    let a = s.open(&p).unwrap();
    let b = s.open(&p).unwrap();
    a.write_at(b"FIRST!", 0).unwrap();
    assert_eq!(read_all(&*b), b"FIRST!");
    drop((a, b));
    assert_eq!(read_all(&*s.open(&p).unwrap()), b"FIRST!");
}

/// The model of [`seeded_operations_match_a_model`]: files by number,
/// names to files.
#[derive(Default)]
struct Model {
    files: Vec<Vec<u8>>,
    names: BTreeMap<String, usize>,
}

/// Seeded sequences of operations, each checked against an in-memory
/// model of the files: `create`, `open`, `remove`, `rename`,
/// `rename_noreplace`, `list`, `sync_dir`, and through open handles
/// `write_at`, `read_at`, `set_len`, `reserve`, `len` and `sync_data`.
/// Error kinds are compared where the contract names one. A handle of a
/// file that loses its last name is dropped (the contract says nothing of
/// such handles). At the end every file is read whole.
pub(crate) fn seeded_operations_match_a_model(ctx: &mut TestContext, f: &Factory) {
    const NAMES: [&str; 5] = ["a", "b", "c", "d.tmp", "e"];
    let (s, d) = (f(ctx), dir(ctx));
    let mut m = Model::default();
    let mut handles: Vec<(Box<dyn StorageFile>, usize)> = Vec::new();
    let mut noreplace: Option<bool> = None;
    let ops = ctx.at_least(300);
    let mut log: Vec<String> = Vec::new();
    for _ in 0..ops {
        let name = NAMES[ctx.next_in(0..NAMES.len())];
        let other = NAMES[ctx.next_in(0..NAMES.len())];
        let op = ctx.next_in(0..14u32);
        log.push(format!("{op} {name} {other}"));
        let what = || format!("operation {} ({name}, {other}) after {log:?}", log.len());
        let drop_file = |handles: &mut Vec<(Box<dyn StorageFile>, usize)>, file: usize| {
            handles.retain(|(_, f)| *f != file);
        };
        match op {
            0 => {
                let r = s.create(&d.join(name));
                if m.names.contains_key(name) {
                    assert_eq!(kind(r), Some(ErrorKind::AlreadyExists), "{}", what());
                } else {
                    let h = r.unwrap_or_else(|e| panic!("{}: {e}", what()));
                    m.files.push(Vec::new());
                    m.names.insert(name.to_owned(), m.files.len() - 1);
                    handles.push((h, m.files.len() - 1));
                }
            }
            1 => {
                let r = s.open(&d.join(name));
                match m.names.get(name) {
                    Some(&file) => {
                        handles.push((r.unwrap_or_else(|e| panic!("{}: {e}", what())), file))
                    }
                    None => assert_eq!(kind(r), Some(ErrorKind::NotFound), "{}", what()),
                }
            }
            2 => {
                let r = s.remove(&d.join(name));
                match m.names.remove(name) {
                    Some(file) => {
                        r.unwrap_or_else(|e| panic!("{}: {e}", what()));
                        drop_file(&mut handles, file);
                    }
                    None => assert_eq!(kind(r), Some(ErrorKind::NotFound), "{}", what()),
                }
            }
            3 if name != other => {
                let r = s.rename(&d.join(name), &d.join(other));
                match m.names.remove(name) {
                    Some(file) => {
                        r.unwrap_or_else(|e| panic!("{}: {e}", what()));
                        if let Some(old) = m.names.insert(other.to_owned(), file) {
                            drop_file(&mut handles, old);
                        }
                    }
                    None => assert!(r.is_err(), "{}: a missing source renamed", what()),
                }
            }
            4 if name != other => {
                let r = s.rename_noreplace(&d.join(name), &d.join(other));
                if kind_ref(&r) == Some(ErrorKind::Unsupported) {
                    assert_ne!(noreplace, Some(true), "{}", what());
                    noreplace = Some(false);
                    continue;
                }
                match (m.names.contains_key(name), m.names.contains_key(other)) {
                    (false, _) => assert!(r.is_err(), "{}: a missing source renamed", what()),
                    (true, true) => {
                        assert_eq!(kind(r), Some(ErrorKind::AlreadyExists), "{}", what());
                    }
                    (true, false) => {
                        r.unwrap_or_else(|e| panic!("{}: {e}", what()));
                        noreplace = Some(true);
                        let file = m.names.remove(name).expect("present");
                        m.names.insert(other.to_owned(), file);
                    }
                }
            }
            5 => {
                let want: Vec<std::ffi::OsString> = m.names.keys().map(Into::into).collect();
                assert_eq!(s.list(&d).unwrap(), want, "{}", what());
            }
            6 => s.sync_dir(&d).unwrap_or_else(|e| panic!("{}: {e}", what())),
            _ if handles.is_empty() => {}
            7 => {
                let i = ctx.next_in(0..handles.len());
                let off = ctx.next_in(0..20_000usize);
                let n = ctx.next_in(1..2000usize);
                let data: Vec<u8> = (0..n).map(|_| ctx.rng().random()).collect();
                let (h, file) = &handles[i];
                h.write_at(&data, off as u64)
                    .unwrap_or_else(|e| panic!("{}: {e}", what()));
                let b = &mut m.files[*file];
                if b.len() < off + n {
                    b.resize(off + n, 0);
                }
                b[off..off + n].copy_from_slice(&data);
            }
            8 => {
                let i = ctx.next_in(0..handles.len());
                let off = ctx.next_in(0..24_000usize);
                let n = ctx.next_in(1..3000usize);
                let (h, file) = &handles[i];
                let mut buf = vec![0u8; n];
                let got = h
                    .read_at(&mut buf, off as u64)
                    .unwrap_or_else(|e| panic!("{}: {e}", what()));
                let b = &m.files[*file];
                let want = n.min(b.len().saturating_sub(off));
                assert_eq!(got, want, "{}", what());
                if want > 0 {
                    assert_eq!(&buf[..got], &b[off..off + got], "{}", what());
                }
            }
            9 => {
                let i = ctx.next_in(0..handles.len());
                let len = ctx.next_in(0..25_000usize);
                let (h, file) = &handles[i];
                h.set_len(len as u64)
                    .unwrap_or_else(|e| panic!("{}: {e}", what()));
                m.files[*file].resize(len, 0);
            }
            10 => {
                let i = ctx.next_in(0..handles.len());
                let (off, n) = (ctx.next_in(0..20_000usize), ctx.next_in(1..8000usize));
                let (h, file) = &handles[i];
                h.reserve(off as u64, n as u64)
                    .unwrap_or_else(|e| panic!("{}: {e}", what()));
                let b = &mut m.files[*file];
                if b.len() < off + n {
                    b.resize(off + n, 0);
                }
            }
            11 => {
                let i = ctx.next_in(0..handles.len());
                let (h, file) = &handles[i];
                let len = h.len().unwrap_or_else(|e| panic!("{}: {e}", what()));
                assert_eq!(len, m.files[*file].len() as u64, "{}", what());
            }
            12 => {
                let i = ctx.next_in(0..handles.len());
                handles[i]
                    .0
                    .sync_data()
                    .unwrap_or_else(|e| panic!("{}: {e}", what()));
            }
            _ => {
                let i = ctx.next_in(0..handles.len());
                handles.swap_remove(i);
            }
        }
    }
    drop(handles);
    for (name, &file) in &m.names {
        let h = s.open(&d.join(name)).unwrap();
        assert_eq!(read_all(&*h), m.files[file], "file {name} at the end");
    }
}

fn kind_ref<T>(r: &io::Result<T>) -> Option<ErrorKind> {
    r.as_ref().err().map(io::Error::kind)
}

/// Makes the behaviour list of the suite: `$callback!($($args)* ;
/// behaviour, …)`, so that the instantiations and [`BEHAVIOURS`] share
/// one list.
macro_rules! storage_behaviours {
    ([$($callback:tt)*] { $($args:tt)* }) => {
        $($callback)*! {
            $($args)* ;
            open_missing_fails_not_found,
            create_fails_on_an_existing_file,
            remove_takes_the_name_away,
            list_is_sorted,
            reads_are_short_only_at_end_of_file,
            writes_read_back_and_set_the_length,
            set_len_truncates_and_extends_with_zeros,
            reserve_extends_with_zeros_and_never_shrinks,
            rename_replaces_the_target,
            rename_noreplace_refuses_an_existing_target,
            try_lock_is_exclusive,
            create_dir_reports_an_existing_directory,
            syncs_and_available_space_succeed,
            data_reads_back_through_other_handles,
            seeded_operations_match_a_model
        }
    };
}
pub(crate) use storage_behaviours;

macro_rules! behaviour_table {
    ( ; $($b:ident),+ ) => {
        /// Every behaviour of the suite, by name.
        pub(crate) const BEHAVIOURS: &[(&str, Behaviour)] = &[$((stringify!($b), $b as Behaviour)),+];
    };
}
storage_behaviours!([behaviour_table] {});

/// The tests of one instantiation; see [`storage_conformance`].
macro_rules! storage_conformance_tests {
    ($name:ident, $factory:expr ; $($b:ident),+) => {
        mod $name {
            #[allow(unused_imports)]
            use super::*;
            $(
                $crate::test_support::runner::lpg_test! {
                    fn $b(ctx) {
                        let f = $factory;
                        $crate::test_support::conformance::storage::$b(ctx, &f);
                    }
                }
            )+
        }
    };
}
pub(crate) use storage_conformance_tests;

/// `storage_conformance!(name, factory)`: one test per behaviour of the
/// [`Storage`] contract in module `name`, on the storage `factory` (a
/// closure `|ctx: &mut TestContext| -> Arc<dyn Storage>`) makes.
macro_rules! storage_conformance {
    ($name:ident, $factory:expr) => {
        $crate::test_support::conformance::storage::storage_behaviours!(
            [$crate::test_support::conformance::storage::storage_conformance_tests] { $name, $factory }
        );
    };
}
pub(crate) use storage_conformance;

/// A defect of [`BrokenStorage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Defect {
    /// `list` returns the names in reverse order.
    UnsortedList,
    /// `read_at` returns at most half of a buffer, inside the file too.
    ShortReadInside,
    /// `set_len` extends with `0xAB` instead of zeros.
    DirtyExtension,
    /// `rename_noreplace` replaces an existing target.
    ReplacingNoreplace,
    /// `try_lock` always succeeds.
    SharedLock,
    /// `create` truncates an existing file instead of failing.
    TruncatingCreate,
    /// `remove` returns success and keeps the file.
    IgnoredRemove,
    /// `reserve` sets the length to the end of its range, shrinking too.
    ShrinkingReserve,
}

impl Defect {
    /// Every defect.
    pub(crate) const ALL: [Defect; 8] = [
        Defect::UnsortedList,
        Defect::ShortReadInside,
        Defect::DirtyExtension,
        Defect::ReplacingNoreplace,
        Defect::SharedLock,
        Defect::TruncatingCreate,
        Defect::IgnoredRemove,
        Defect::ShrinkingReserve,
    ];
}

/// A deliberately broken test double: [`crate::storage::FsStorage`] with
/// one [`Defect`], which the suite must detect.
pub(crate) struct BrokenStorage(pub(crate) Defect);

struct BrokenFile(Box<dyn StorageFile>, Defect);

struct NoLock;

impl crate::storage::StorageLock for NoLock {}

impl Storage for BrokenStorage {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        Ok(Box::new(BrokenFile(
            crate::storage::FsStorage.open(path)?,
            self.0,
        )))
    }

    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        if self.0 == Defect::TruncatingCreate && path.exists() {
            let f = crate::storage::FsStorage.open(path)?;
            f.set_len(0)?;
            return Ok(Box::new(BrokenFile(f, self.0)));
        }
        Ok(Box::new(BrokenFile(
            crate::storage::FsStorage.create(path)?,
            self.0,
        )))
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        if self.0 == Defect::IgnoredRemove {
            return Ok(());
        }
        crate::storage::FsStorage.remove(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        crate::storage::FsStorage.rename(from, to)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        if self.0 == Defect::ReplacingNoreplace {
            return crate::storage::FsStorage.rename(from, to);
        }
        crate::storage::FsStorage.rename_noreplace(from, to)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<std::ffi::OsString>> {
        let mut names = crate::storage::FsStorage.list(dir)?;
        if self.0 == Defect::UnsortedList {
            names.reverse();
        }
        Ok(names)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        crate::storage::FsStorage.create_dir(path)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        crate::storage::FsStorage.sync_dir(dir)
    }

    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn crate::storage::StorageLock>> {
        if self.0 == Defect::SharedLock {
            crate::storage::FsStorage.open(path)?;
            return Ok(Box::new(NoLock));
        }
        crate::storage::FsStorage.try_lock(path)
    }

    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        crate::storage::FsStorage.available_space(dir)
    }
}

impl StorageFile for BrokenFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        if self.1 == Defect::ShortReadInside && buf.len() > 1 {
            let half = buf.len() / 2;
            return self.0.read_at(&mut buf[..half], offset);
        }
        self.0.read_at(buf, offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.0.write_at(buf, offset)
    }

    fn sync_data(&self) -> io::Result<()> {
        self.0.sync_data()
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        let old = self.0.len()?;
        self.0.set_len(len)?;
        if self.1 == Defect::DirtyExtension && len > old {
            self.0.write_at(&vec![0xAB; (len - old) as usize], old)?;
        }
        Ok(())
    }

    fn len(&self) -> io::Result<u64> {
        self.0.len()
    }

    fn reserve(&self, offset: u64, len: u64) -> io::Result<()> {
        if self.1 == Defect::ShrinkingReserve {
            return self.0.set_len(offset + len);
        }
        self.0.set_len(self.0.len()?.max(offset + len))
    }
}
