//! Tests of the temporary locations (rmp #251; TS-05 Locations;
//! FR-LIM-008). The RAM-backed locations are directories of the test's
//! `GRAPH_DIR` that a [`FakeProbe`] reports as tmpfs, with the space it
//! is told: no test depends on the machine's mounts or free space.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rand::RngExt;

use super::*;
use crate::obs::recording::RecordingSink;
use crate::storage::FsStorage;
use crate::storage::StorageFile;
use crate::storage::engine::{Engine, Tuning};
use crate::storage::fault::{Fault, FaultStorage, Kind};
use crate::storage::spill::{OP_KIND, Quota, RowSpool, SpillDir, SpillWriter, TMP, WRITE_BUFFER};
use crate::test_support::{OWNER, TestContext, graph_dir, lpg_test};

const CAP: u64 = 16 << 20;

/// A probe over directories of the test: `ram` are tmpfs of `size`
/// bytes whose free space is `size` less the bytes of the files under
/// them; `solid` are solid-state; anything else (the database) is
/// `db_medium`. Each directory is its own device.
struct FakeProbe {
    ram: Vec<PathBuf>,
    solid: Vec<PathBuf>,
    db_medium: Medium,
    size: u64,
}

/// The bytes of the files under `dir`, one level of folders deep.
fn usage(dir: &Path) -> u64 {
    let mut n = 0;
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let m = e.metadata().unwrap();
        if m.is_dir() {
            n += usage(&e.path());
        } else {
            n += m.len();
        }
    }
    n
}

impl Probe for FakeProbe {
    fn candidates(&self) -> Vec<PathBuf> {
        self.solid.iter().chain(&self.ram).cloned().collect()
    }

    fn place(&self, dir: &Path) -> io::Result<Place> {
        let dev = rustix::fs::stat(dir)?.st_ino;
        let medium = if self.ram.iter().any(|r| dir.starts_with(r)) {
            Medium::Ram
        } else if self.solid.iter().any(|r| dir.starts_with(r)) {
            Medium::Solid
        } else {
            self.db_medium
        };
        Ok(Place { medium, dev })
    }

    fn space(&self, dir: &Path) -> io::Result<Space> {
        let root = self
            .ram
            .iter()
            .find(|r| dir.starts_with(r))
            .expect("space is asked of RAM tiers only");
        Ok(Space {
            free: self.size.saturating_sub(usage(root)),
            size: self.size,
        })
    }
}

/// A database at `db` on the crate's `FsStorage` with the plan `plan`.
fn engine(db: &Path, plan: &TempPlan) -> Engine {
    std::fs::create_dir_all(db).unwrap();
    Engine::create_with(
        db,
        Arc::new(FsStorage),
        CAP,
        OWNER,
        Arc::new(RecordingSink::default()),
        Tuning::default(),
        plan,
    )
    .unwrap()
}

fn reopen(db: &Path, plan: &TempPlan) -> Engine {
    Engine::open_with(
        db,
        Arc::new(FsStorage),
        CAP,
        Arc::new(RecordingSink::default()),
        Tuning::default(),
        plan,
    )
    .unwrap()
}

fn detect(probe: FakeProbe) -> TempPlan {
    TempPlan {
        dirs: None,
        detect: true,
        probe: Arc::new(probe),
    }
}

/// `n` records of random lengths (1 to 300 bytes) from the test's seed.
fn records(ctx: &mut TestContext, n: usize) -> Vec<Vec<u8>> {
    (0..n)
        .map(|_| {
            let len = ctx.rng().random_range(1..=300usize);
            (0..len).map(|_| ctx.rng().random()).collect()
        })
        .collect()
}

/// Pushes `recs` through a spool of `dir` that spills at once, and
/// returns the paths of its file's segments and the records read back.
fn spool_through(e: &Engine, dir: SpillDir, recs: &[Vec<u8>]) -> (Vec<PathBuf>, Vec<Vec<u8>>) {
    let (segs, out) = spool_segments(e, dir, recs);
    (segs.into_iter().map(|(p, _)| p).collect(), out)
}

/// [`spool_through`] with the length of each segment.
fn spool_segments(
    e: &Engine,
    dir: SpillDir,
    recs: &[Vec<u8>],
) -> (Vec<(PathBuf, u64)>, Vec<Vec<u8>>) {
    let mut b = Quota::new(e.pool(), 0);
    let mut spool = RowSpool::new(dir);
    for r in recs {
        spool.push(r, &mut b).unwrap();
    }
    assert!(spool.spilled());
    let mut out = Vec::with_capacity(recs.len());
    while let Some(r) = spool.next(&mut b).unwrap() {
        out.push(r.to_vec());
    }
    let segs = match &spool.state {
        super::super::Spool::ReadFile { reader, .. } => {
            let f = reader.file();
            let segs = f.segs.as_slice();
            (0..segs.len())
                .map(|k| (segs[k].path.clone(), f.segs.end(k, f.len()) - segs[k].start))
                .collect()
        }
        _ => unreachable!("a spilled spool reads its file"),
    };
    (segs, out)
}

/// The entries of `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

/// The private folder of the database in `root`: its only entry.
fn private(root: &Path) -> PathBuf {
    let n = names(root);
    assert_eq!(
        n.len(),
        1,
        "one private folder in {}: {n:?}",
        root.display()
    );
    assert!(n[0].starts_with("lpg-"), "{n:?}");
    root.join(&n[0])
}

lpg_test! {
    /// rmp #251: with the crate's storage and a detected RAM-backed
    /// location, a spill file is created there, in a private folder
    /// (`0700`, file `0600`), not in `tmp/`; a solid-state candidate is
    /// not used for a database on a solid-state device; the records come
    /// back as pushed; the files go when dropped and the folder with the
    /// engine.
    fn a_detected_ram_location_takes_the_spill_first(ctx) {
        let g = graph_dir();
        let (ram, ssd, db) = (g.path().join("ram"), g.path().join("ssd"), g.path().join("db"));
        std::fs::create_dir_all(&ram).unwrap();
        std::fs::create_dir_all(&ssd).unwrap();
        let e = engine(&db, &detect(FakeProbe {
            ram: vec![ram.clone()],
            solid: vec![ssd.clone()],
            db_medium: Medium::Solid,
            size: 1 << 30,
        }));
        assert_eq!(e.core().temp.len(), 2, "{:?}", e.core().temp);
        assert!(names(&ssd).is_empty(), "a disk no faster than the database's is not used");
        let folder = private(&ram);
        let mode = std::fs::symlink_metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let recs = records(ctx, 3_000);
        let mut b = Quota::new(e.pool(), 0);
        let mut spool = RowSpool::new(e.spill_dir(OP_KIND));
        for r in &recs {
            spool.push(r, &mut b).unwrap();
        }
        let path = spool.file_path().unwrap();
        assert_eq!(path.parent().unwrap(), folder);
        let m = std::fs::symlink_metadata(&path).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
        assert_eq!(m.uid(), std::fs::metadata(&folder).unwrap().uid());
        assert!(names(&db.join(crate::storage::spill::TMP)).is_empty(), "nothing in tmp/");
        let mut out = Vec::new();
        while let Some(r) = spool.next(&mut b).unwrap() {
            out.push(r.to_vec());
        }
        assert!(out == recs, "the records come back as pushed");
        drop(spool);
        assert!(names(&folder).is_empty(), "the file is removed with the spool");
        drop(b);
        e.close().unwrap();
        assert!(names(&ram).is_empty(), "the folder is removed with the engine");
    }
}

lpg_test! {
    /// rmp #251: a RAM-backed location whose free space less its reserve
    /// is smaller than the spill takes the file's first segments, and
    /// the file continues in `tmp/`, with the same records as a spill
    /// without the RAM location. A later file starts in the RAM location
    /// again once it has room.
    fn a_small_ram_location_continues_on_the_next_with_identical_records(ctx) {
        let g = graph_dir();
        let (ram, db, plain) = (g.path().join("ram"), g.path().join("db"), g.path().join("plain"));
        std::fs::create_dir_all(&ram).unwrap();
        // 2 MiB: the reserve is its 1 MiB floor, so about 1 MiB is usable.
        let size = 2 << 20;
        let e = engine(&db, &detect(FakeProbe {
            ram: vec![ram.clone()],
            solid: Vec::new(),
            db_medium: Medium::Solid,
            size,
        }));
        let recs = records(ctx, 20_000); // About 3 MiB.
        let (segs, out) = spool_segments(&e, e.spill_dir(OP_KIND), &recs);
        assert!(segs.len() >= 2, "{segs:?}");
        let folder = private(&ram);
        let tmp = db.join(crate::storage::spill::TMP);
        let in_ram: u64 = segs
            .iter()
            .filter(|(p, _)| p.parent().unwrap() == folder)
            .map(|(_, n)| n)
            .sum();
        assert_eq!(segs[0].0.parent().unwrap(), folder);
        assert_eq!(segs.last().unwrap().0.parent().unwrap(), tmp);
        assert!(in_ram > 0 && in_ram <= size - reserve(size), "the RAM location kept its reserve: {segs:?}");
        let control = engine(&plain, &TempPlan::default());
        let (cpaths, cout) = spool_through(&control, control.spill_dir(OP_KIND), &recs);
        assert_eq!(cpaths.len(), 1);
        assert!(out == cout && out == recs, "identical records");
        assert!(names(&folder).is_empty() && names(&tmp).is_empty());
        // The RAM location has room again: a small spill goes there.
        let (paths, _) = spool_through(&e, e.spill_dir(OP_KIND), &recs[..100]);
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].parent().unwrap(), folder);
    }
}

lpg_test! {
    /// rmp #251: a write that fails with ENOSPC in the middle of a file
    /// continues the file on the next tier, and the bytes read back are
    /// those written; ENOSPC on the last tier fails with `StorageFull`
    /// and removes every segment.
    fn enospc_mid_file_continues_on_the_next_tier(ctx) {
        let g = graph_dir();
        let (a, b) = (g.path().join("a"), g.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let fa = Arc::new(FaultStorage::new(Box::new(FsStorage)));
        let fb = Arc::new(FaultStorage::new(Box::new(FsStorage)));
        let probe: Arc<dyn Probe> = Arc::new(SysProbe);
        let tiers = Tiers::of(
            vec![(fa.clone(), a.clone(), false), (fb.clone(), b.clone(), false)],
            probe,
        );
        let sink = Arc::new(RecordingSink::default());
        let mut dir = SpillDir::caller_in(tiers.clone(), "t", sink.clone());
        let n = 3 * WRITE_BUFFER + 1234;
        let bytes: Vec<u8> = (0..n).map(|_| ctx.rng().random()).collect();
        // The third flush in `a` fails.
        fa.fail_nth(Kind::WriteAt, fa.count(Kind::WriteAt) + 3, Fault::NoSpace);
        let mut w = SpillWriter::new(dir.create().unwrap(), Vec::with_capacity(WRITE_BUFFER)).unwrap();
        w.write(&bytes).unwrap();
        let (file, _) = w.finish().unwrap();
        let paths = file.paths();
        assert_eq!(paths, vec![a.join("t-0"), b.join("t-0.1")]);
        // The fault storage holds unsynced writes in its own view, so the
        // segment's length is the file's record of it.
        assert_eq!(file.segs.end(0, file.len()), 2 * WRITE_BUFFER as u64, "two whole flushes in `a`");
        let mut out = Vec::new();
        file.read_blocks(0, file.blocks(), &mut out).unwrap();
        assert!(out == bytes, "the bytes read back are those written");
        drop(file);
        assert!(fa.list(&a).unwrap().is_empty() && fb.list(&b).unwrap().is_empty());
        // ENOSPC on the last tier as well.
        fa.fail_nth(Kind::WriteAt, fa.count(Kind::WriteAt) + 1, Fault::NoSpace);
        fb.fail_nth(Kind::WriteAt, fb.count(Kind::WriteAt) + 1, Fault::NoSpace);
        let mut w = SpillWriter::new(dir.create().unwrap(), Vec::with_capacity(WRITE_BUFFER)).unwrap();
        let err = w.write(&bytes).unwrap_err();
        assert!(
            matches!(&err, crate::storage::error::Error::Io(e) if e.kind() == io::ErrorKind::StorageFull),
            "{err:?}"
        );
        drop(w);
        assert!(fa.list(&a).unwrap().is_empty() && fb.list(&b).unwrap().is_empty(), "every segment removed");
    }
}

lpg_test! {
    /// rmp #251: the application's list is used as given, in its order:
    /// the first directory (RAM-backed, small) then the second, never
    /// `tmp/`, and the records come back as pushed; the database's
    /// `tmp/` in the list is used as itself.
    fn an_application_list_is_used_in_order(ctx) {
        let g = graph_dir();
        let (first, second, db) = (g.path().join("first"), g.path().join("second"), g.path().join("db"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let probe = FakeProbe {
            ram: vec![first.clone()],
            solid: Vec::new(),
            db_medium: Medium::Rotational,
            size: 2 << 20,
        };
        let plan = TempPlan {
            dirs: Some(vec![first.clone(), second.clone()]),
            detect: false,
            probe: Arc::new(probe),
        };
        let e = engine(&db, &plan);
        assert_eq!(e.core().temp.len(), 2);
        let recs = records(ctx, 20_000);
        let (paths, out) = spool_through(&e, e.spill_dir(OP_KIND), &recs);
        let (pf, ps) = (private(&first), private(&second));
        assert!(paths.len() >= 2, "{paths:?}");
        assert_eq!(paths[0].parent().unwrap(), pf);
        assert!(paths[1..].iter().all(|p| p.parent().unwrap() == ps), "{paths:?}");
        assert!(out == recs);
        assert!(names(&db.join(crate::storage::spill::TMP)).is_empty());
        e.close().unwrap();
        // The database's `tmp/` named in the list is the database's tier.
        let tmp = db.join(crate::storage::spill::TMP);
        let plan = TempPlan {
            dirs: Some(vec![tmp.clone()]),
            ..plan
        };
        let e = reopen(&db, &plan);
        assert_eq!(e.core().temp.len(), 1);
        assert_eq!(e.core().temp.dir(0), tmp);
        e.close().unwrap();
        // A directory that cannot hold a private folder fails the open.
        let plan = TempPlan {
            dirs: Some(vec![g.path().join("missing")]),
            ..plan
        };
        assert!(Engine::open_with(
            &db,
            Arc::new(FsStorage),
            CAP,
            Arc::new(RecordingSink::default()),
            Tuning::default(),
            &plan,
        )
        .is_err());
    }
}

lpg_test! {
    /// rmp #251: at open, the folders of the same database that an
    /// earlier process left in a RAM-backed location are emptied and
    /// removed; a symbolic link of that name is not followed (its
    /// target keeps its file) and the folders of another database stay.
    fn leftovers_in_a_ram_location_are_removed_at_open(ctx) {
        let g = graph_dir();
        let (ram, db, other) = (g.path().join("ram"), g.path().join("db"), g.path().join("other"));
        std::fs::create_dir_all(&ram).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("keep"), b"k").unwrap();
        let probe = || FakeProbe {
            ram: vec![ram.clone()],
            solid: Vec::new(),
            db_medium: Medium::Solid,
            size: 1 << 30,
        };
        let e = engine(&db, &detect(probe()));
        let own = private(&ram);
        let name = own.file_name().unwrap().to_str().unwrap().to_owned();
        let id = name.rsplit_once('.').unwrap().0.to_owned();
        e.close().unwrap();
        // The folder and a file a crash of this process would have left;
        // the next open, of the same process id, takes another name.
        std::fs::create_dir(&own).unwrap();
        let left = own.join("op-0");
        let junk: Vec<u8> = (0..4096).map(|_| ctx.rng().random()).collect();
        std::fs::write(&left, junk).unwrap();
        // As left by crashed processes 4194301 and 4194302 of this
        // database, and a link planted under one of its names.
        let stale = ram.join(format!("{id}.4194301"));
        std::fs::create_dir(&stale).unwrap();
        std::fs::write(stale.join("op-7"), b"x").unwrap();
        std::os::unix::fs::symlink(&other, ram.join(format!("{id}.4194302"))).unwrap();
        let foreign = ram.join("lpg-1-2.3");
        std::fs::create_dir(&foreign).unwrap();
        let e = reopen(&db, &detect(probe()));
        assert!(!left.exists() && !own.exists(), "the file and folder left are removed");
        assert!(!stale.exists(), "the stale folder is removed");
        assert!(other.join("keep").exists(), "a link is not followed");
        assert!(foreign.exists(), "another database's folder stays");
        let mut n = names(&ram);
        n.retain(|x| x.starts_with(&format!("{id}.")) && !x.ends_with(".4194302"));
        assert_eq!(n.len(), 1, "only this open's folder: {n:?}");
        e.close().unwrap();
    }
}

/// A wrapper of `FsStorage` that forwards `allows_temp_locations` and
/// counts the bytes written through it, by path.
#[derive(Default)]
struct Counting {
    written: Arc<std::sync::Mutex<Vec<(PathBuf, u64)>>>,
    /// The opens still allowed under a `tmp/`; none left, no folder is
    /// listed either, as at the limit of open files. `None` without a limit.
    opens: std::sync::Mutex<Option<usize>>,
}

struct CountingFile {
    inner: Box<dyn StorageFile>,
    path: PathBuf,
    written: Arc<std::sync::Mutex<Vec<(PathBuf, u64)>>>,
}

impl Counting {
    fn wrap(&self, path: &Path, f: Box<dyn StorageFile>) -> Box<dyn StorageFile> {
        Box::new(CountingFile {
            inner: f,
            path: path.to_path_buf(),
            written: self.written.clone(),
        })
    }
}

impl Storage for Counting {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        if path.parent().is_some_and(|d| d.ends_with(TMP))
            && let Some(left) = self.opens.lock().unwrap().as_mut()
        {
            *left = left
                .checked_sub(1)
                .ok_or(io::Error::from(rustix::io::Errno::MFILE))?;
        }
        Ok(self.wrap(path, FsStorage.open(path)?))
    }
    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        Ok(self.wrap(path, FsStorage.create(path)?))
    }
    fn remove(&self, path: &Path) -> io::Result<()> {
        FsStorage.remove(path)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        FsStorage.rename(from, to)
    }
    fn list(&self, dir: &Path) -> io::Result<Vec<std::ffi::OsString>> {
        if *self.opens.lock().unwrap() == Some(0) {
            return Err(rustix::io::Errno::MFILE.into());
        }
        FsStorage.list(dir)
    }
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        FsStorage.create_dir(path)
    }
    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        FsStorage.sync_dir(dir)
    }
    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn crate::storage::StorageLock>> {
        FsStorage.try_lock(path)
    }
    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        FsStorage.available_space(dir)
    }
    fn allows_temp_locations(&self) -> bool {
        FsStorage.allows_temp_locations()
    }
}

impl StorageFile for CountingFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.inner.read_at(buf, offset)
    }
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.written
            .lock()
            .unwrap()
            .push((self.path.clone(), buf.len() as u64));
        self.inner.write_at(buf, offset)
    }
    fn sync_data(&self) -> io::Result<()> {
        self.inner.sync_data()
    }
    fn set_len(&self, len: u64) -> io::Result<()> {
        self.inner.set_len(len)
    }
    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }
    fn reserve(&self, offset: u64, len: u64) -> io::Result<()> {
        self.inner.reserve(offset, len)
    }
}

lpg_test! {
    /// rmp #251: a wrapper of `FsStorage` that forwards
    /// `allows_temp_locations` keeps the detected RAM-backed location, and
    /// every byte of the spill file there is written through the wrapper.
    fn a_forwarding_wrapper_keeps_the_tiers_and_sees_their_io(ctx) {
        let g = graph_dir();
        let (ram, db) = (g.path().join("ram"), g.path().join("db"));
        std::fs::create_dir_all(&ram).unwrap();
        std::fs::create_dir_all(&db).unwrap();
        let written = Arc::new(std::sync::Mutex::new(Vec::new()));
        let storage = Arc::new(Counting {
            written: written.clone(),
            ..Counting::default()
        });
        let e = Engine::create_with(
            &db,
            storage,
            CAP,
            OWNER,
            Arc::new(RecordingSink::default()),
            Tuning::default(),
            &detect(FakeProbe {
                ram: vec![ram.clone()],
                solid: Vec::new(),
                db_medium: Medium::Solid,
                size: 1 << 30,
            }),
        )
        .unwrap();
        assert_eq!(e.core().temp.len(), 2);
        written.lock().unwrap().clear();
        let recs = records(ctx, 3_000);
        let (segs, out) = spool_segments(&e, e.spill_dir(OP_KIND), &recs);
        assert!(out == recs);
        assert_eq!(segs.len(), 1);
        let folder = private(&ram);
        assert_eq!(segs[0].0.parent().unwrap(), folder);
        let through: u64 = written
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| *p == segs[0].0)
            .map(|(_, n)| n)
            .sum();
        assert_eq!(through, segs[0].1, "every byte of the file went through the wrapper");
        e.close().unwrap();
    }
}

lpg_test! {
    /// rmp #642: a close that opens the files at rest up to the limit of open
    /// files removes them all; those that it opened are still read.
    fn a_close_at_the_limit_of_open_files_removes_the_spill_files(ctx) {
        let g = graph_dir();
        let db = g.path().join("db");
        std::fs::create_dir_all(&db).unwrap();
        let storage = Arc::new(Counting::default());
        let e = Engine::create_with(
            &db,
            storage.clone(),
            CAP,
            OWNER,
            Arc::new(RecordingSink::default()),
            Tuning::default(),
            &TempPlan::default(),
        )
        .unwrap();
        let bytes = records(ctx, 200).concat();
        let files: Vec<_> = (0..5)
            .map(|_| {
                let file = e.spill_dir(OP_KIND).create().unwrap();
                let mut w = SpillWriter::new(file, Vec::with_capacity(WRITE_BUFFER)).unwrap();
                w.write(&bytes).unwrap();
                let mut file = w.finish().unwrap().0;
                file.rest();
                file
            })
            .collect();
        let tmp = db.join(TMP);
        assert_eq!(names(&tmp).len(), 5);
        *storage.opens.lock().unwrap() = Some(3);
        e.close().unwrap();
        assert_eq!(*storage.opens.lock().unwrap(), Some(0), "the limit is reached");
        assert_eq!(names(&tmp), [""; 0]);
        let read = files
            .iter()
            .filter(|f| {
                let mut out = Vec::new();
                f.read_blocks(0, f.blocks(), &mut out).is_ok() && out == bytes
            })
            .count();
        assert_eq!(read, 3, "the files opened before the limit");
    }
}

lpg_test! {
    /// rmp #251: a storage the application provides that keeps the
    /// default of `allows_temp_locations`, here a wrapper of `FsStorage`
    /// that does not forward it, keeps its spill files in `tmp/` even when
    /// locations are detected or listed.
    fn a_custom_storage_keeps_its_spill_files_in_tmp(ctx) {
        let g = graph_dir();
        let (ram, db) = (g.path().join("ram"), g.path().join("db"));
        std::fs::create_dir_all(&ram).unwrap();
        std::fs::create_dir_all(&db).unwrap();
        let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
        fault.skip_device_sync();
        for dirs in [None, Some(vec![ram.clone()])] {
            let plan = TempPlan {
                dirs,
                detect: true,
                probe: Arc::new(FakeProbe {
                    ram: vec![ram.clone()],
                    solid: Vec::new(),
                    db_medium: Medium::Solid,
                    size: 1 << 30,
                }),
            };
            let e = if fault.exists(&db.join("CONTROL")).unwrap() {
                Engine::open_with(&db, fault.clone(), CAP, Arc::new(RecordingSink::default()), Tuning::default(), &plan)
            } else {
                Engine::create_with(&db, fault.clone(), CAP, OWNER, Arc::new(RecordingSink::default()), Tuning::default(), &plan)
            }
            .unwrap();
            assert_eq!(e.core().temp.len(), 1);
            let recs = records(ctx, 500);
            let (paths, out) = spool_through(&e, e.spill_dir(OP_KIND), &recs);
            assert_eq!(paths.len(), 1);
            assert_eq!(paths[0].parent().unwrap(), db.join(crate::storage::spill::TMP));
            assert!(out == recs);
            assert!(names(&ram).is_empty(), "nothing in the other location");
            e.close().unwrap();
        }
    }
}

/// rmp #251: the reserve is 5 % of the size within [1 MiB, 4 GiB].
#[test]
fn the_reserve_is_five_percent_within_its_bounds() {
    assert_eq!(reserve(0), MIN_RESERVE);
    assert_eq!(reserve(10 << 20), MIN_RESERVE);
    assert_eq!(reserve(100 << 20), 5 << 20);
    assert_eq!(reserve(16 << 30), (16u64 << 30) / 20);
    assert_eq!(reserve(1 << 40), MAX_RESERVE);
}

/// rmp #251: the system probe answers for the database's own directory
/// and classifies every candidate it can stat; an anonymous device
/// (major 0) is of unknown speed. What it finds depends on the machine,
/// so only consistency is asserted.
#[test]
fn the_system_probe_is_consistent() {
    let g = graph_dir();
    let p = SysProbe.place(g.path()).unwrap();
    assert_eq!(p.dev, rustix::fs::stat(g.path()).unwrap().st_dev);
    let s = SysProbe.space(g.path()).unwrap();
    assert!(s.free <= s.size);
    for c in SysProbe.candidates() {
        assert!(c.is_absolute());
        if let Ok(p) = SysProbe.place(&c) {
            assert_eq!(p.dev, rustix::fs::stat(&c).unwrap().st_dev);
        }
    }
    assert_eq!(rotational(rustix::fs::makedev(0, 42)), Medium::Unknown);
}

/// A probe whose one RAM directory has `free` bytes free of `size`,
/// counting its measurements.
struct Counted {
    free: std::sync::atomic::AtomicU64,
    size: u64,
    calls: std::sync::atomic::AtomicU64,
    memory: Option<Space>,
}

impl Probe for Counted {
    fn candidates(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    fn place(&self, _: &Path) -> io::Result<Place> {
        Ok(Place {
            medium: Medium::Ram,
            dev: 1,
        })
    }
    fn space(&self, _: &Path) -> io::Result<Space> {
        use std::sync::atomic::Ordering::Relaxed;
        self.calls.fetch_add(1, Relaxed);
        Ok(Space {
            free: self.free.load(Relaxed),
            size: self.size,
        })
    }
    fn memory(&self) -> Option<Space> {
        self.memory
    }
}

/// rmp #251: a RAM-backed tier measures its free space only when the half
/// of its last headroom it granted is spent: 1 000 writes of 64 KiB into
/// 512 MiB of headroom take one measurement, not 1 000; a write larger
/// than the headroom is refused, and a full device makes the next write
/// measure again.
#[test]
fn a_ram_tier_measures_its_space_once_per_halved_headroom() {
    use std::sync::atomic::Ordering::Relaxed;
    let size = 1u64 << 30;
    let probe = Arc::new(Counted {
        free: std::sync::atomic::AtomicU64::new(512 * (1 << 20) + reserve(size)),
        size,
        calls: std::sync::atomic::AtomicU64::new(0),
        memory: None,
    });
    let tiers = Tiers::of(
        vec![(Arc::new(FsStorage), PathBuf::from("/ram"), true)],
        probe.clone(),
    );
    for _ in 0..1_000 {
        assert!(tiers.room(0, 64 << 10));
    }
    assert_eq!(
        probe.calls.load(Relaxed),
        1,
        "one measurement grants 256 MiB"
    );
    // The device fills: the budget is dropped and the next write measures.
    tiers.full(0);
    probe.free.store(reserve(size) + (32 << 10), Relaxed);
    assert!(
        !tiers.room(0, 64 << 10),
        "64 KiB do not fit in 32 KiB of headroom"
    );
    assert_eq!(probe.calls.load(Relaxed), 2);
    assert!(tiers.room(0, 16 << 10), "16 KiB fit");
}

lpg_test! {
    /// rmp #251: `EDQUOT` (a user quota, as on tmpfs mounted `usrquota`)
    /// counts as a full location: a write that exceeds the quota of the
    /// first tier continues the file on the next, with the same bytes.
    fn a_quota_error_continues_on_the_next_tier(ctx) {
        let g = graph_dir();
        let (a, b) = (g.path().join("a"), g.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let fa = Arc::new(FaultStorage::new(Box::new(FsStorage)));
        let tiers = Tiers::of(
            vec![(fa.clone(), a.clone(), true), (Arc::new(FsStorage), b.clone(), false)],
            Arc::new(Counted {
                free: std::sync::atomic::AtomicU64::new(1 << 30),
                size: 1 << 31,
                calls: std::sync::atomic::AtomicU64::new(0),
                memory: None,
            }),
        );
        let mut dir = SpillDir::caller_in(tiers, "q", Arc::new(RecordingSink::default()));
        let bytes: Vec<u8> = (0..2 * WRITE_BUFFER + 77).map(|_| ctx.rng().random()).collect();
        fa.fail_nth(Kind::WriteAt, fa.count(Kind::WriteAt) + 2, Fault::Quota);
        let mut w = SpillWriter::new(dir.create().unwrap(), Vec::with_capacity(WRITE_BUFFER)).unwrap();
        w.write(&bytes).unwrap();
        let (file, _) = w.finish().unwrap();
        assert_eq!(file.paths(), vec![a.join("q-0"), b.join("q-0.1")]);
        let mut out = Vec::new();
        file.read_blocks(0, file.blocks(), &mut out).unwrap();
        assert!(out == bytes);
        // A quota at create passes over the tier too.
        fa.fail_nth(Kind::Create, fa.count(Kind::Create) + 1, Fault::Quota);
        let f = dir.create().unwrap();
        assert_eq!(f.path(), b.join("q-1"));
    }
}

/// rmp #251: the memory cgroup bounds a RAM-backed tier's headroom: with
/// 1 GiB free on the file system but 40 MiB free under `memory.max` =
/// 100 MiB (reserve 5 MiB), 64 KiB fit and 40 MiB do not; without a
/// cgroup bound the file system's headroom governs.
#[test]
fn the_memory_cgroup_bounds_a_ram_tier() {
    let size = 1u64 << 31;
    let bounded = |memory| {
        Tiers::of(
            vec![(
                Arc::new(FsStorage) as Arc<dyn Storage>,
                PathBuf::from("/ram"),
                true,
            )],
            Arc::new(Counted {
                free: std::sync::atomic::AtomicU64::new(1 << 30),
                size,
                calls: std::sync::atomic::AtomicU64::new(0),
                memory,
            }),
        )
    };
    let cg = Space {
        free: 40 << 20,
        size: 100 << 20,
    };
    let t = bounded(Some(cg));
    assert!(
        !t.room(0, 40 << 20),
        "40 MiB exceed 40 MiB less the 5 MiB reserve"
    );
    assert!(t.room(0, 64 << 10));
    let t = bounded(None);
    assert!(
        t.room(0, 400 << 20),
        "no cgroup bound: the file system's headroom"
    );
    assert_eq!(headroom(cg), 35 << 20);
}

/// rmp #251: the system's cgroup reading is consistent: no bound, or a
/// bound whose free part does not exceed its limit. What it finds
/// depends on where the test runs.
#[test]
fn the_system_cgroup_reading_is_consistent() {
    if let Some(s) = SysProbe.memory() {
        assert!(s.free <= s.size && s.size > 0, "{s:?}");
    }
}

lpg_test! {
    /// rmp #251: at open, a folder of this database left in a detection
    /// candidate that this open does not use (here the open uses the
    /// application's list) is removed too.
    fn leftovers_in_an_unused_candidate_are_removed_at_open(ctx) {
        let g = graph_dir();
        let (ram, listed, db) = (g.path().join("ram"), g.path().join("listed"), g.path().join("db"));
        std::fs::create_dir_all(&ram).unwrap();
        std::fs::create_dir_all(&listed).unwrap();
        let probe = || FakeProbe {
            ram: vec![ram.clone()],
            solid: Vec::new(),
            db_medium: Medium::Solid,
            size: 1 << 30,
        };
        let plan = TempPlan {
            dirs: Some(vec![listed.clone()]),
            detect: false,
            probe: Arc::new(probe()),
        };
        let e = engine(&db, &plan);
        let own = private(&listed);
        let id = own.file_name().unwrap().to_str().unwrap().rsplit_once('.').unwrap().0.to_owned();
        e.close().unwrap();
        let stale = ram.join(format!("{id}.4194301"));
        std::fs::create_dir(&stale).unwrap();
        let junk: Vec<u8> = (0..512).map(|_| ctx.rng().random()).collect();
        std::fs::write(stale.join("sort-3"), junk).unwrap();
        let e = reopen(&db, &plan);
        assert!(!stale.exists(), "the folder in the unused candidate is removed");
        assert!(names(&ram).is_empty());
        e.close().unwrap();
    }
}

/// rmp #406: a killed process leaves its private folder and its open spill
/// files in the temporary directory, and deleting the database does not
/// remove them: they stay under `lpg-<dev>-<ino>.<pid>`, where `<dev>` and
/// `<ino>`, in hexadecimal, are the device and inode numbers of the
/// database directory, and only an open of that database removes them.
#[test]
fn a_killed_process_leaves_its_folder_until_the_database_opens() {
    use crate::test_support::child;
    use std::ffi::OsStr;
    use std::io::{BufRead, BufReader};
    const DIR: &str = "LPG_TEST_SPILL_DIR";
    let plan = |root: &Path| TempPlan {
        dirs: Some(vec![root.join("temp")]),
        ..TempPlan::default()
    };
    if child::role().is_some() {
        let root = PathBuf::from(std::env::var_os(DIR).unwrap());
        let e = engine(&root.join("db"), &plan(&root));
        let mut b = Quota::new(e.pool(), 0);
        let mut spool = RowSpool::new(e.spill_dir(OP_KIND));
        for _ in 0..5_000 {
            spool.push(&[7; 200], &mut b).unwrap();
        }
        assert!(spool.spilled());
        println!("SPILLED");
        loop {
            std::thread::park();
        }
    }
    let test = child::test_path(
        module_path!(),
        "a_killed_process_leaves_its_folder_until_the_database_opens",
    );
    for delete in [true, false] {
        let g = graph_dir();
        let (db, temp) = (g.path().join("db"), g.path().join("temp"));
        std::fs::create_dir(&temp).unwrap();
        let mut c = child::spawn(&test, "spill", &[(DIR, OsStr::new(g.path()))]);
        let pid = c.child.id();
        let seen = BufReader::new(c.child.stdout.take().unwrap())
            .lines()
            .any(|l| l.unwrap().ends_with("SPILLED"));
        let stderr = c.kill();
        assert!(seen, "the child did not spill: {stderr}");
        let m = std::fs::metadata(&db).unwrap();
        let want = format!("lpg-{:x}-{:x}.{pid}", m.dev(), m.ino());
        assert_eq!(names(&temp), [want.as_str()]);
        let files = names(&temp.join(&want));
        assert!(!files.is_empty(), "the open spill files are left");
        if delete {
            std::fs::remove_dir_all(&db).unwrap();
            println!("after the kill and the deletion of the database: {want}/{files:?}");
            assert_eq!(names(&temp), [want.as_str()]);
            assert_eq!(names(&temp.join(&want)), files);
        } else {
            let e = reopen(&db, &plan(g.path()));
            assert!(!temp.join(&want).exists(), "the open removes the leftover");
            e.close().unwrap();
            assert!(names(&temp).is_empty());
        }
    }
}
