//! Unit tests of the mock storage wrappers and of `FaultStorage`'s seeded
//! generator and error rates (rmp #101). The wrappers' conformance to the
//! whole storage contract is rmp #104.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};

use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;
use rustix::io::Errno;

use super::*;
use crate::storage::fault::{Crash, FaultStorage};
use crate::storage::{FsStorage, Storage, StorageFile, StorageLock};
use crate::test_support::child;
use crate::test_support::env::{Base, StoragePin, Suppress};
use crate::test_support::lifecycle::payload_text;
use crate::test_support::random::Config;
use crate::test_support::runner::{Outcome, run_with};
use crate::test_support::{graph_dir, lpg_test};

/// What [`Broken`] gets wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Breach {
    UnsortedList,
    ShortRead,
    OpenMissingNotNotFound,
    CreateReplaces,
    RenameNoreplaceReplaces,
    LockKeptAfterDrop,
}

/// A test double over [`FsStorage`] that breaks one documented contract.
/// With `lstat`, [`Storage::exists`] is [`FsStorage`]'s, as under the
/// framework's stacks; without, the trait's default, which lists the
/// parent (rmp #183).
struct Broken {
    breach: Breach,
    kept: Mutex<Vec<Box<dyn StorageLock>>>,
    lstat: bool,
}

impl Storage for Broken {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        match FsStorage.open(path) {
            Err(e) if self.breach == Breach::OpenMissingNotNotFound => {
                assert_eq!(e.kind(), io::ErrorKind::NotFound);
                Err(io::ErrorKind::PermissionDenied.into())
            }
            Ok(f) if self.breach == Breach::ShortRead => Ok(Box::new(ShortFile(f))),
            r => r,
        }
    }

    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        if self.breach == Breach::CreateReplaces && path.exists() {
            FsStorage.remove(path)?;
        }
        FsStorage.create(path)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        FsStorage.remove(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        FsStorage.rename(from, to)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        if self.breach == Breach::RenameNoreplaceReplaces {
            return FsStorage.rename(from, to);
        }
        FsStorage.rename_noreplace(from, to)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        let mut names = FsStorage.list(dir)?;
        if self.breach == Breach::UnsortedList {
            names.reverse();
        }
        Ok(names)
    }

    fn exists(&self, path: &Path) -> io::Result<bool> {
        if self.lstat {
            FsStorage.exists(path)
        } else {
            ListOnly.exists(path)
        }
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        FsStorage.create_dir(path)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        FsStorage.sync_dir(dir)
    }

    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn StorageLock>> {
        let guard = FsStorage.try_lock(path)?;
        if self.breach == Breach::LockKeptAfterDrop {
            self.kept.lock().unwrap().push(guard);
            return Ok(Box::new(NoLock));
        }
        Ok(guard)
    }

    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        FsStorage.available_space(dir)
    }
}

/// [`FsStorage`] with the trait's default [`Storage::exists`], which lists
/// the parent.
struct ListOnly;

impl Storage for ListOnly {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        FsStorage.open(path)
    }
    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        FsStorage.create(path)
    }
    fn remove(&self, path: &Path) -> io::Result<()> {
        FsStorage.remove(path)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        FsStorage.rename(from, to)
    }
    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        FsStorage.list(dir)
    }
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        FsStorage.create_dir(path)
    }
    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        FsStorage.sync_dir(dir)
    }
    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn StorageLock>> {
        FsStorage.try_lock(path)
    }
    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        FsStorage.available_space(dir)
    }
}

/// rmp #183: [`FsStorage`]'s `lstat` answer of [`Storage::exists`] is the
/// trait's default, a listing of the parent, for a file, a directory, a
/// dangling symbolic link, a missing name, a missing parent and a parent
/// that is a file.
#[test]
fn fs_exists_agrees_with_the_listing_default() {
    let dir = graph_dir();
    let d = dir.path();
    std::fs::write(d.join("file"), b"f").unwrap();
    std::fs::create_dir(d.join("dir")).unwrap();
    std::os::unix::fs::symlink(d.join("nowhere"), d.join("dangling")).unwrap();
    for (name, want) in [
        ("file", Some(true)),
        ("dir", Some(true)),
        ("dangling", Some(true)),
        ("missing", Some(false)),
        ("missing/x", Some(false)),
        ("file/x", None),
    ] {
        let p = d.join(name);
        let fs = FsStorage.exists(&p);
        let listed = ListOnly.exists(&p);
        assert_eq!(fs.as_ref().ok(), want.as_ref(), "{name}: {fs:?}");
        assert_eq!(listed.as_ref().ok(), want.as_ref(), "{name}: {listed:?}");
    }
}

/// [`FsStorage`] that counts its listings.
struct Counting(Arc<AtomicUsize>);

impl Storage for Counting {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        FsStorage.open(path)
    }
    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        FsStorage.create(path)
    }
    fn remove(&self, path: &Path) -> io::Result<()> {
        FsStorage.remove(path)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        FsStorage.rename(from, to)
    }
    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        FsStorage.rename_noreplace(from, to)
    }
    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        self.0.fetch_add(1, AtomicOrdering::Relaxed);
        FsStorage.list(dir)
    }
    fn exists(&self, path: &Path) -> io::Result<bool> {
        FsStorage.exists(path)
    }
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        FsStorage.create_dir(path)
    }
    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        FsStorage.sync_dir(dir)
    }
    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn StorageLock>> {
        FsStorage.try_lock(path)
    }
    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        FsStorage.available_space(dir)
    }
}

/// rmp #183: the existence checks of [`AssertingStorage`] over a storage
/// that answers [`Storage::exists`] itself list no directory, so the cost
/// of a `create`, a failed `open`, a `rename_noreplace` or a `create_dir`
/// does not grow with the directory; every check still sees an existing
/// name.
#[test]
fn asserting_checks_existence_without_listing_the_directory() {
    let dir = graph_dir();
    let d = dir.path().join("tmp");
    let lists = Arc::new(AtomicUsize::new(0));
    let violations = Arc::new(Violations::default());
    let s = AssertingStorage::new(Box::new(Counting(lists.clone())), violations.clone());
    s.create_dir(&d).unwrap();
    for i in 0..100 {
        drop(s.create(&d.join(format!("sort-{i}"))).unwrap());
    }
    let kind = |r: io::Result<()>| r.unwrap_err().kind();
    assert_eq!(
        s.create(&d.join("sort-0")).err().unwrap().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(
        s.open(&d.join("missing")).err().unwrap().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(
        kind(s.rename_noreplace(&d.join("sort-1"), &d.join("sort-2"))),
        io::ErrorKind::AlreadyExists
    );
    s.rename_noreplace(&d.join("sort-1"), &d.join("moved"))
        .unwrap();
    assert_eq!(kind(s.create_dir(&d)), io::ErrorKind::AlreadyExists);
    assert!(violations.all().is_empty(), "{:?}", violations.all());
    assert_eq!(lists.load(AtomicOrdering::Relaxed), 0);
}

/// A file whose reads return half of what they could.
struct ShortFile(Box<dyn StorageFile>);

impl StorageFile for ShortFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let half = buf.len() / 2;
        self.0.read_at(&mut buf[..half], offset)
    }
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.0.write_at(buf, offset)
    }
    fn sync_data(&self) -> io::Result<()> {
        self.0.sync_data()
    }
    fn set_len(&self, len: u64) -> io::Result<()> {
        self.0.set_len(len)
    }
    fn len(&self) -> io::Result<u64> {
        self.0.len()
    }
    fn reserve(&self, offset: u64, len: u64) -> io::Result<()> {
        self.0.reserve(offset, len)
    }
}

struct NoLock;
impl StorageLock for NoLock {}

/// A breach, the text its message holds, and the calls that trigger it.
type Scenario<'a> = (Breach, &'a str, &'a dyn Fn(&dyn Storage));

/// Runs `f` and returns its panic message, or `None` if it did not panic.
fn panic_of(f: impl FnOnce()) -> Option<String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .err()
        .map(|p| payload_text(&*p))
}

/// Each contract breach of a broken test double fails with its own
/// message, the call log, and an entry in the run's violations; the same
/// calls through [`FsStorage`] pass.
#[test]
fn asserting_storage_reports_each_contract_breach_of_a_broken_double() {
    let dir = graph_dir();
    let d = dir.path();
    std::fs::write(d.join("a"), [7u8; 100]).unwrap();
    std::fs::write(d.join("b"), b"b").unwrap();
    std::fs::write(d.join("LOCK"), b"").unwrap();
    let scenarios: [Scenario<'_>; 6] = [
        (Breach::UnsortedList, "is not strictly sorted", &|s| {
            s.list(d).unwrap();
        }),
        (Breach::ShortRead, "before the end of the file", &|s| {
            let f = s.open(&d.join("a")).unwrap();
            f.read_at(&mut [0; 10], 0).unwrap();
        }),
        (Breach::OpenMissingNotNotFound, "not NotFound", &|s| {
            let _ = s.open(&d.join("missing"));
        }),
        (Breach::CreateReplaces, "create of the existing", &|s| {
            let _ = s.create(&d.join("b"));
        }),
        (
            Breach::RenameNoreplaceReplaces,
            "rename_noreplace onto the existing",
            &|s| {
                std::fs::write(d.join("c"), b"c").unwrap();
                let _ = s.rename_noreplace(&d.join("c"), &d.join("b"));
            },
        ),
        (
            Breach::LockKeptAfterDrop,
            "is still held after its guard was dropped",
            &|s| {
                drop(s.try_lock(&d.join("LOCK")).unwrap());
            },
        ),
    ];
    let both = scenarios
        .iter()
        .flat_map(|&(b, w, r)| [(b, w, r, false), (b, w, r, true)]);
    for (breach, want, run, lstat) in both {
        let violations = Arc::new(Violations::default());
        let broken = Box::new(Broken {
            breach,
            kept: Mutex::new(Vec::new()),
            lstat,
        });
        let s = AssertingStorage::new(broken, violations.clone());
        let message =
            panic_of(|| run(&s)).unwrap_or_else(|| panic!("{breach:?} (lstat {lstat}) passed"));
        assert!(
            message.starts_with("AssertingStorage: "),
            "{breach:?}: {message}"
        );
        assert!(message.contains(want), "{breach:?}: {message}");
        assert!(
            message.contains("calls, oldest first:"),
            "{breach:?}: {message}"
        );
        assert_eq!(violations.all(), [message], "{breach:?}");
        // Releases the lock `Broken` kept.
        drop(s);
        // The same calls through the file system pass.
        let fine = Arc::new(Violations::default());
        let s = AssertingStorage::new(Box::new(FsStorage), fine.clone());
        assert_eq!(panic_of(|| run(&s)), None, "{breach:?} through FsStorage");
        assert!(fine.all().is_empty());
    }
    // `create_dir` serves only a database's `tmp/`.
    let violations = Arc::new(Violations::default());
    let s = AssertingStorage::new(Box::new(FsStorage), violations.clone());
    s.create_dir(&d.join("tmp")).unwrap();
    assert_eq!(
        s.create_dir(&d.join("tmp")).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    let m = panic_of(|| drop(s.create_dir(&d.join("other")))).unwrap();
    assert!(
        m.contains("the crate creates only a database's tmp/"),
        "{m}"
    );
    assert_eq!(violations.all().len(), 1);
}

/// A handle left open is listed with the backtrace of its opening; past
/// the limit an open or create fails with `EMFILE` and creates nothing;
/// closing a handle makes room again.
#[test]
fn handle_tracking_lists_open_handles_with_backtraces_and_refuses_past_the_limit() {
    let dir = graph_dir();
    let d = dir.path();
    let handles = Arc::new(Handles::new(3));
    let s = HandleTrackingStorage::new(Box::new(FsStorage), handles.clone());
    let a = s.create(&d.join("a")).unwrap();
    let b = s.create(&d.join("b")).unwrap();
    std::fs::write(d.join("LOCK"), b"").unwrap();
    let lock = s.try_lock(&d.join("LOCK")).unwrap();
    assert_eq!(handles.count(), 3);
    let full = s.create(&d.join("c")).err().unwrap();
    assert_eq!(full.raw_os_error(), Some(Errno::MFILE.raw_os_error()));
    assert!(!d.join("c").exists(), "a refused create creates nothing");
    assert_eq!(
        s.open(&d.join("a")).err().unwrap().raw_os_error(),
        Some(Errno::MFILE.raw_os_error())
    );
    drop(b);
    let again = s.open(&d.join("a")).unwrap();
    let leaks = handles.leaks();
    assert_eq!(leaks.len(), 3, "{leaks:?}");
    assert!(leaks.iter().any(|l| l.starts_with("lock ")), "{leaks:?}");
    let first = leaks.iter().find(|l| l.contains("/a opened at:")).unwrap();
    assert!(
        first.contains("handle_tracking_lists_open_handles_with_backtraces"),
        "the backtrace names the opening test: {first}"
    );
    drop((a, again, lock));
    assert_eq!(handles.count(), 0);
    assert!(handles.leaks().is_empty());
    // A failed open frees its slot.
    assert!(s.open(&d.join("missing")).is_err());
    assert_eq!(handles.count(), 0);
}

/// A run whose stack pins `stack` (`LPG_TEST_STORAGE`).
fn pinned(stack: &str) -> Rc<Config> {
    let mut config = Config::from_env().unwrap();
    config.overrides.storage = Some(StoragePin {
        base: Base::NoFlush,
        wrappers: Some(stack.split('>').filter_map(Wrapper::from_name).collect()),
    });
    Rc::new(config)
}

/// The extras of `dir` are there, unchanged.
fn extras_intact(dir: &Path) {
    assert_eq!(
        std::fs::read(dir.join(EXTRA_FILE)).unwrap(),
        EXTRA_BYTES,
        "{}",
        dir.display()
    );
    assert!(dir.join(EXTRA_DIR).is_dir(), "{}", dir.display());
    assert_eq!(std::fs::read_dir(dir.join(EXTRA_DIR)).unwrap().count(), 0);
}

/// TS-05 Leftovers: the files and the directory `ExtrasStorage` adds to a
/// database directory and to a backup target stay untouched through
/// create, commit, checkpoint, backup, close, migrate and open.
#[test]
fn extras_are_left_untouched_by_create_open_checkpoint_backup_and_migrate() {
    let config = pinned("AssertingStorage>ExtrasStorage");
    let test = "test_support::storage::tests::extras_are_left_untouched";
    let out = run_with(&config, test, &[], None, |ctx| {
        assert!(
            ctx.env().stack().contains(">ExtrasStorage>"),
            "{}",
            ctx.env()
        );
        ctx.env().suppress(Suppress::Cranky);
        let e = ctx.new_engine();
        let location = e.core().location.clone();
        extras_intact(&location);
        crate::query::exec::tests::support::rows(&e, "INSERT (:T {v: 1})");
        e.checkpoint().unwrap();
        let target = ctx.temp_dir().join("backup");
        std::fs::create_dir(&target).unwrap();
        e.backup(&target).unwrap();
        e.close().unwrap();
        extras_intact(&location);
        extras_intact(&target);
        let storage = ctx.life.storages[&location].clone();
        assert!(
            crate::ops::migrate::migrate(&location, &*storage)
                .unwrap()
                .is_none()
        );
        let e = ctx.open_engine(&location);
        e.close().unwrap();
        extras_intact(&location);
        // The crate's own listing shows them; `tmp/` has none.
        let names = FsStorage.list(&location).unwrap();
        assert!(names.iter().any(|n| n == EXTRA_FILE) && names.iter().any(|n| n == EXTRA_DIR));
        // Through the test's storage stack: a `FaultStorage` in it keeps
        // each removed, not yet directory-synced spill file as a hidden
        // `.fault-backup-N` (crash simulation), which a raw listing shows.
        assert!(
            storage
                .list(&location.join(crate::storage::spill::TMP))
                .unwrap()
                .is_empty()
        );
    });
    assert_eq!(out, Outcome::Ran);
}

lpg_test! {
    /// The target of the verbose and leaked-handle self-tests.
    fn child_target_storage(ctx) {
        let Some(role) = child::role() else { return };
        let storage = ctx.new_storage();
        let d = ctx.temp_dir().join("d");
        std::fs::create_dir(&d).unwrap();
        let f = storage.create(&d.join("f")).unwrap();
        f.write_at(b"x", 0).unwrap();
        f.sync_data().unwrap();
        storage.sync_dir(&d).unwrap();
        eprintln!("STACK {}", ctx.env().stack());
        if role == "leak" {
            std::mem::forget(f);
        }
    }
}

/// With `LPG_TEST_VERBOSE=1` the stack holds `VerboseStorage`, which logs
/// every call with its thread and result; without it, nothing is logged.
#[test]
fn verbose_storage_logs_every_call_when_switched_on() {
    let target = child::test_path(module_path!(), "child_target_storage");
    let out = child::run(&target, "verbose", &[("LPG_TEST_VERBOSE", OsStr::new("1"))]);
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{text}");
    assert!(text.contains(">VerboseStorage>"), "{text}");
    for call in ["create", "write_at", "sync_data", "sync_dir"] {
        let line = text
            .lines()
            .find(|l| l.starts_with("VerboseStorage: [") && l.contains(&format!("] {call} ")))
            .unwrap_or_else(|| panic!("no {call} line: {text}"));
        assert!(line.ends_with("-> ok"), "{line}");
    }
    let out = child::run(&target, "verbose", &[("LPG_TEST_VERBOSE", OsStr::new("0"))]);
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{text}");
    assert!(!text.contains("VerboseStorage"), "{text}");
}

/// A storage handle the test leaves open fails the test at its end, with
/// the backtrace of the handle's opening and a reproduce line.
#[test]
fn a_leaked_storage_handle_fails_the_test_with_its_backtrace() {
    let target = child::test_path(module_path!(), "child_target_storage");
    let stack = OsStr::new("FaultStorage>HandleTrackingStorage>NoFlush");
    let out = child::run(&target, "leak", &[("LPG_TEST_STORAGE", stack)]);
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("storage handles opened by the test are still open at its end"),
        "{text}"
    );
    assert!(text.contains("opened at:"), "{text}");
    assert!(
        text.contains("child_target_storage"),
        "the backtrace names the test: {text}"
    );
    assert!(text.contains("REPRODUCE WITH: "), "{text}");
    assert!(
        text.contains("LPG_TEST_STORAGE='FaultStorage>HandleTrackingStorage>NoFlush'"),
        "{text}"
    );
    let out = child::run(&target, "keep", &[("LPG_TEST_STORAGE", stack)]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Writes 64 single bytes over a durable zero file in `dir` through `s`,
/// unsynced, crashes with `mode` and returns the durable bytes.
fn crash_outcome(dir: &Path, s: &FaultStorage, mode: Crash) -> Vec<u8> {
    let path = dir.join("f");
    let f = s.create(&path).unwrap();
    f.write_at(&[0; 64], 0).unwrap();
    f.sync_data().unwrap();
    s.sync_dir(dir).unwrap();
    for i in 0..64u8 {
        f.write_at(&[i + 1], u64::from(i)).unwrap();
    }
    s.crash(mode).unwrap();
    std::fs::read(&path).unwrap()
}

/// Runs a fixed sequence of 300 calls through `s` in `dir`, and returns
/// which failed.
fn rate_pattern(dir: &Path, s: &FaultStorage) -> Vec<bool> {
    let f = s.create(&dir.join("g")).unwrap();
    let mut failed = Vec::new();
    for i in 0..100u64 {
        failed.push(f.write_at(&[1; 8], i * 8).is_err());
        failed.push(f.read_at(&mut [0; 8], i * 8).is_err());
        failed.push(f.sync_data().is_err());
    }
    failed
}

/// rmp #101: `FaultStorage` draws its crash outcomes and its rate-based
/// errors from `ChaCha8Rng`: the same seed gives the same outcome and the
/// same failing calls on two runs; another seed differs; a rate of 0 fails
/// nothing; a failed write is not applied.
#[test]
fn fault_storage_crashes_and_rate_errors_follow_the_seed() {
    let base = graph_dir();
    let mut n = 0;
    let mut sub = || {
        n += 1;
        let d = base.path().join(n.to_string());
        std::fs::create_dir(&d).unwrap();
        d
    };
    for mode in [Crash::KeepRandom { seed: 7 }, Crash::Tear { seed: 7 }] {
        let one = crash_outcome(&sub(), &FaultStorage::new(Box::new(FsStorage)), mode);
        let two = crash_outcome(&sub(), &FaultStorage::new(Box::new(FsStorage)), mode);
        assert_eq!(one, two, "{mode:?}");
        let kept = one.iter().filter(|&&b| b != 0).count();
        assert!(0 < kept && kept < 64, "{mode:?} kept {kept}");
    }
    let other = crash_outcome(
        &sub(),
        &FaultStorage::new(Box::new(FsStorage)),
        Crash::KeepRandom { seed: 8 },
    );
    let seven = crash_outcome(
        &sub(),
        &FaultStorage::new(Box::new(FsStorage)),
        Crash::KeepRandom { seed: 7 },
    );
    assert_ne!(other, seven);

    let with = |seed: u64, rate: f64| {
        let s = FaultStorage::with_rng(Box::new(FsStorage), ChaCha8Rng::seed_from_u64(seed));
        s.set_error_rate(rate);
        s
    };
    let a = rate_pattern(&sub(), &with(1, 0.2));
    let b = rate_pattern(&sub(), &with(1, 0.2));
    assert_eq!(a, b);
    let failures = a.iter().filter(|&&f| f).count();
    assert!(
        (20..=100).contains(&failures),
        "{failures} of 300 failed at rate 0.2"
    );
    assert_ne!(rate_pattern(&sub(), &with(2, 0.2)), a);
    assert!(!rate_pattern(&sub(), &with(1, 0.0)).contains(&true));

    // The open rate fails `open` and `create`, and nothing else.
    let d = sub();
    let s = FaultStorage::with_rng(Box::new(FsStorage), ChaCha8Rng::seed_from_u64(3));
    let f = s.create(&d.join("h")).unwrap();
    f.write_at(b"durable", 0).unwrap();
    f.sync_data().unwrap();
    s.set_open_error_rate(0.5);
    let opens: Vec<bool> = (0..100).map(|_| s.open(&d.join("h")).is_err()).collect();
    let failed = opens.iter().filter(|&&f| f).count();
    assert!((25..=75).contains(&failed), "{failed} of 100 opens failed");
    let creates = (0..50)
        .filter(|i| s.create(&d.join(format!("c{i}"))).is_err())
        .count();
    assert!(
        (10..=40).contains(&creates),
        "{creates} of 50 creates failed"
    );
    for _ in 0..20 {
        f.write_at(b"x", 0).unwrap();
    }
    // A failed write has no effect.
    let s = with(5, 1.0);
    let d = sub();
    let g = s.create(&d.join("g")).unwrap();
    assert_eq!(
        g.write_at(b"lost", 0).unwrap_err().raw_os_error(),
        Some(Errno::IO.raw_os_error())
    );
    assert_eq!(g.len().unwrap(), 0);
}
