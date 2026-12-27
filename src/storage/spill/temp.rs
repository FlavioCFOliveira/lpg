//! Temporary locations, fastest first (TS-05 Spill files, Locations;
//! FR-LIM-008; rmp #251).
//!
//! - **Tiers** ([`Tiers`]). The ordered directories in which spill files
//!   are created. A file starts in the first tier with room and, when a
//!   tier has no room left, also while it is being written, continues in
//!   a segment on the next one ([`super::SpillFile`]); only when every
//!   tier is full does the write fail with `StorageFull` (FR-REC-007).
//! - **Which tiers.** A storage decides
//!   ([`crate::storage::Storage::allows_temp_locations`]): by default it
//!   has one tier, the database's `tmp/` folder. With
//!   [`crate::storage::FsStorage`], or a storage that wraps it and
//!   forwards the call, the application's ordered list of
//!   directories when it gives one, used as given; otherwise the detected
//!   locations ([`Probe`]): the RAM-backed file systems (tmpfs, ramfs)
//!   among the candidates, then a candidate on a solid-state device when
//!   the database is on a rotational one, then the database's `tmp/`.
//!   Candidates on the database's device, or on the device of an earlier
//!   tier, are skipped. The candidates are well-known names, after
//!   SQLite's search order for its temporary directory, `TMPDIR`,
//!   `/var/tmp`, `/usr/tmp`, `/tmp` (R-SQLITE @ `9598b32`
//!   `src/os_unix.c:6295-6320`, public domain), with `/dev/shm`, the
//!   tmpfs of POSIX shared memory, added and the obsolete `/usr/tmp`
//!   left out. `$XDG_RUNTIME_DIR` is not a candidate: the XDG Base
//!   Directory Specification says applications "should not place larger
//!   files in it". PostgreSQL's `temp_tablespaces` and DuckDB's
//!   `temp_directory` take the locations from the administrator and
//!   never move a file between them when one is full; the continuation
//!   on the next tier is lpg's (user decision 2026-12-20).
//! - **Reserve.** A RAM-backed tier is used only while its free space
//!   (`statvfs` `f_bavail`), less a reserve, holds the next write; that
//!   space is not charged to the memory cap. The reserve is 5 % of the
//!   file system's size, at least 1 MiB and at most 4 GiB
//!   ([`reserve`]): systemd-journald's default `RuntimeKeepFree=` for
//!   its own tmpfs, 5 % of the file system's size capped at 4 GiB, with
//!   1 MiB when the size is unknown (systemd @ `d478e6a`
//!   `src/libsystemd/sd-journal/journal-file.c:71-75, 4508-4513`,
//!   `journald.conf(5)`; LGPL-2.1, studied, no code copied). A ramfs
//!   reports no size and no free space, so it never has room. A tier
//!   that reports `ENOSPC` or `EDQUOT` (a user quota, as on tmpfs mounted
//!   `usrquota`) is full ([`is_no_space`]).
//! - **Memory cgroup.** tmpfs pages are charged to the memory cgroup of
//!   the process that writes them ("A memory area is charged to the
//!   cgroup which instantiated it"; `memory.stat` `shmem`: "cached
//!   filesystem data that is swap-backed, such as tmpfs";
//!   `Documentation/admin-guide/cgroup-v2.rst` @ `87b6975`, Memory
//!   Interface Files and Memory Ownership), and reaching `memory.max`
//!   invokes the OOM killer in the cgroup. So the headroom of a RAM-backed
//!   tier is also bounded by the process's cgroup v2: the tightest of its
//!   cgroup and ancestors, `memory.max − memory.current`, less a reserve
//!   derived from `memory.max` as above ([`SysProbe`]). No cgroup v2, or
//!   `memory.max` = `max` everywhere, sets no bound.
//! - **Private folders.** In a tier outside the database's location the
//!   files live in `lpg-<dev>-<ino>.<pid>`, mode `0700`, where `<dev>`
//!   and `<ino>` identify the database's directory and `<pid>` is the
//!   process; a file is created `0600` with `O_EXCL | O_NOFOLLOW`
//!   ([`create_private`]) and then opened, written, read and removed
//!   through the database's storage, so that a wrapper sees all its I/O.
//!   At create and open, the
//!   folders of the same database left by earlier processes, which
//!   cannot be using it while this process holds its `LOCK`, are emptied
//!   and removed, as `tmp/` is, in the tiers of this open and in every
//!   other detection candidate ([`super::clear_tmp`]): each is opened
//!   with `O_NOFOLLOW | O_DIRECTORY`, and emptied through that handle
//!   only if it belongs to this process's user. The folder of this open
//!   is removed when the last spill file and the engine release it.

use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, CWD, Dir, Mode, OFlags};

// `std` directly, not `crate::sync`: no model checker runs the tiers.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard};

use super::TMP;
use crate::storage::error::Result;
#[cfg(doc)]
use crate::storage::error::is_no_space;
use crate::storage::{Storage, StorageFile};
use crate::sync::Arc;

/// The speed class of a location, fastest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Medium {
    /// tmpfs or ramfs.
    Ram,
    /// A block device whose `queue/rotational` is 0.
    Solid,
    /// Anything else: no block device (btrfs, overlayfs, NFS) or no
    /// answer.
    Unknown,
    /// A block device whose `queue/rotational` is 1.
    Rotational,
}

/// Where a directory is: its speed class and its device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) medium: Medium,
    /// `st_dev` of the directory.
    pub(crate) dev: u64,
}

/// The space of a file system, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Space {
    /// Free to an unprivileged writer (`f_bavail × f_frsize`).
    pub(crate) free: u64,
    /// The file system's size (`f_blocks × f_frsize`).
    pub(crate) size: u64,
}

/// How temporary locations are found and measured. [`SysProbe`] asks the
/// system; tests give their own, so that they depend neither on the
/// machine's mounts nor on its free space.
pub(crate) trait Probe: Send + Sync {
    /// The candidate directories, in order.
    fn candidates(&self) -> Vec<PathBuf>;
    /// The speed class and device of `dir`.
    ///
    /// # Errors
    ///
    /// Any I/O error of the system calls.
    fn place(&self, dir: &Path) -> io::Result<Place>;
    /// The space of the file system that holds `dir`.
    ///
    /// # Errors
    ///
    /// Any I/O error of the system calls.
    fn space(&self, dir: &Path) -> io::Result<Space>;
    /// The memory bound of the process's cgroup v2 that leaves the least
    /// headroom: `free` = `memory.max − memory.current`, `size` =
    /// `memory.max`; `None` without a bound. The default has none.
    fn memory(&self) -> Option<Space> {
        None
    }
}

/// `TMPFS_MAGIC` of `linux/magic.h`.
const TMPFS_MAGIC: i64 = 0x0102_1994;
/// `RAMFS_MAGIC` of `linux/magic.h`.
const RAMFS_MAGIC: i64 = 0x8584_58f6;

/// The system's [`Probe`]: `statfs`, `stat`, `statvfs` and
/// `/sys/dev/block/<major>:<minor>/queue/rotational`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SysProbe;

impl Probe for SysProbe {
    /// `$TMPDIR` when absolute, `/dev/shm`, `/tmp`, `/var/tmp` (module
    /// documentation).
    fn candidates(&self) -> Vec<PathBuf> {
        let mut c = Vec::with_capacity(4);
        if let Some(t) = std::env::var_os("TMPDIR").map(PathBuf::from)
            && t.is_absolute()
        {
            c.push(t);
        }
        c.extend(["/dev/shm", "/tmp", "/var/tmp"].map(PathBuf::from));
        c
    }

    fn place(&self, dir: &Path) -> io::Result<Place> {
        let dev = rustix::fs::stat(dir)?.st_dev;
        // `f_type` is `__fsword_t`, signed on some targets: compare as
        // the unsigned 32-bit magic numbers they are.
        let kind = rustix::fs::statfs(dir)?.f_type as i64 & 0xffff_ffff;
        let medium = if kind == TMPFS_MAGIC || kind == RAMFS_MAGIC {
            Medium::Ram
        } else {
            rotational(dev)
        };
        Ok(Place { medium, dev })
    }

    /// `/proc/self/cgroup` (`0::<path>`), then `memory.max` and
    /// `memory.current` of `/sys/fs/cgroup/<path>` and of each ancestor
    /// that has them.
    fn memory(&self) -> Option<Space> {
        let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        let rel = text.lines().find_map(|l| l.strip_prefix("0::"))?;
        let root = Path::new("/sys/fs/cgroup");
        let mut dir = root.join(rel.trim().trim_start_matches('/'));
        let read = |d: &Path, f: &str| -> Option<u64> {
            std::fs::read_to_string(d.join(f)).ok()?.trim().parse().ok()
        };
        let mut best: Option<Space> = None;
        loop {
            // `max` does not parse: no limit at this level.
            if let (Some(max), Some(cur)) = (read(&dir, "memory.max"), read(&dir, "memory.current"))
            {
                let s = Space {
                    free: max.saturating_sub(cur),
                    size: max,
                };
                if best.is_none_or(|b| headroom(s) < headroom(b)) {
                    best = Some(s);
                }
            }
            if dir.as_path() == root || !dir.pop() || !dir.starts_with(root) {
                return best;
            }
        }
    }

    fn space(&self, dir: &Path) -> io::Result<Space> {
        let s = rustix::fs::statvfs(dir)?;
        Ok(Space {
            free: s.f_bavail.saturating_mul(s.f_frsize),
            size: s.f_blocks.saturating_mul(s.f_frsize),
        })
    }
}

/// The speed class of the block device `dev` from sysfs: the device's
/// own `queue/` (a disk, a device-mapper or md device), else its parent's
/// (a partition).
fn rotational(dev: u64) -> Medium {
    let (major, minor) = (rustix::fs::major(dev), rustix::fs::minor(dev));
    if major == 0 {
        // Anonymous devices: btrfs, overlayfs, NFS, FUSE.
        return Medium::Unknown;
    }
    let base = format!("/sys/dev/block/{major}:{minor}");
    for q in ["queue/rotational", "../queue/rotational"] {
        if let Ok(s) = std::fs::read_to_string(format!("{base}/{q}")) {
            return match s.trim() {
                "0" => Medium::Solid,
                "1" => Medium::Rotational,
                _ => Medium::Unknown,
            };
        }
    }
    Medium::Unknown
}

/// The least reserve of a RAM-backed tier: systemd-journald's
/// `DEFAULT_KEEP_FREE` (module documentation).
pub(crate) const MIN_RESERVE: u64 = 1 << 20;
/// The largest reserve: journald's `KEEP_FREE_UPPER`.
pub(crate) const MAX_RESERVE: u64 = 4 << 30;

/// The headroom of `s`: its free space less its [`reserve`].
pub(crate) fn headroom(s: Space) -> u64 {
    s.free.saturating_sub(reserve(s.size))
}

/// The space a RAM-backed tier of `size` bytes keeps free: 5 % of its
/// size within [[`MIN_RESERVE`], [`MAX_RESERVE`]] (module documentation).
pub(crate) fn reserve(size: u64) -> u64 {
    (size / 20).clamp(MIN_RESERVE, MAX_RESERVE)
}

/// Where the temporary locations come from (the open and create options).
#[derive(Clone)]
pub(crate) struct TempPlan {
    /// The application's directories, used in this order; `None` to
    /// detect them.
    pub(crate) dirs: Option<Vec<PathBuf>>,
    /// Whether to detect locations when `dirs` is `None`; otherwise only
    /// the database's `tmp/` is used. On by default, off under
    /// `cfg(test)`: a test's spill files stay in its `GRAPH_DIR`
    /// (CLAUDE.md, Tests) unless it detects through its own probe.
    pub(crate) detect: bool,
    /// How locations are found and measured.
    pub(crate) probe: Arc<dyn Probe>,
}

impl Default for TempPlan {
    fn default() -> TempPlan {
        TempPlan {
            dirs: None,
            detect: !cfg!(test),
            probe: Arc::new(SysProbe),
        }
    }
}

impl TempPlan {
    /// The default plan with the application's directories `dirs`, if
    /// any.
    pub(crate) fn with_dirs(dirs: Option<Vec<PathBuf>>) -> TempPlan {
        TempPlan {
            dirs,
            ..TempPlan::default()
        }
    }
}

/// One temporary location.
struct Tier {
    dir: PathBuf,
    /// The storage of its files: the database's, or a test's.
    storage: Arc<dyn Storage>,
    /// Whether the location is RAM-backed: used only while its free
    /// space, less its reserve, holds the next write.
    ram: bool,
    /// Whether `dir` is a private folder of this open, removed with the
    /// tiers.
    own: bool,
    /// Bytes a RAM-backed tier may still take before its free space is
    /// measured again ([`Tiers::room`]).
    budget: AtomicU64,
}

/// The ordered temporary locations of one open (module documentation).
pub(crate) struct Tiers {
    tiers: Vec<Tier>,
    probe: Arc<dyn Probe>,
    /// Whether the open has ended ([`Tiers::retire`]). Held shared while a
    /// name is created, opened or removed.
    retired: RwLock<bool>,
    /// The files at rest ([`Tiers::rest`]) by path. Locked after `retired`.
    resting: Mutex<HashMap<PathBuf, Resting>>,
}

/// A file that no handle holds open: its tier and, once the open has ended,
/// the handle that its owner reads it through.
type Resting = (usize, Option<Arc<dyn StorageFile>>);

impl std::fmt::Debug for Tiers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.tiers.iter().map(|t| (&t.dir, t.ram)))
            .finish()
    }
}

impl Tiers {
    /// One tier, `dir` through `storage`: the `tmp/` of a storage the
    /// application provides, and the caller's directory of
    /// [`super::SpillDir::caller`].
    pub(crate) fn single(storage: Arc<dyn Storage>, dir: PathBuf) -> Arc<Tiers> {
        Arc::new(Tiers {
            tiers: vec![Tier {
                dir,
                storage,
                ram: false,
                own: false,
                budget: AtomicU64::new(0),
            }],
            probe: Arc::new(SysProbe),
            retired: RwLock::new(false),
            resting: Mutex::default(),
        })
    }

    /// Tests only: the tiers `(storage, dir, ram)`, in order, measured by
    /// `probe`.
    #[cfg(test)]
    pub(crate) fn of(
        tiers: Vec<(Arc<dyn Storage>, PathBuf, bool)>,
        probe: Arc<dyn Probe>,
    ) -> Arc<Tiers> {
        Arc::new(Tiers {
            tiers: tiers
                .into_iter()
                .map(|(s, dir, ram)| Tier {
                    dir,
                    storage: s,
                    ram,
                    own: false,
                    budget: AtomicU64::new(0),
                })
                .collect(),
            probe,
            retired: RwLock::new(false),
            resting: Mutex::default(),
        })
    }

    /// The tiers of the database at `location` on `storage`, by `plan`
    /// (module documentation). The database's `tmp/` was emptied
    /// ([`super::clear_tmp`]); the private folders of earlier processes
    /// are removed here.
    ///
    /// # Errors
    ///
    /// [`crate::storage::error::Error::Io`] when the database's directory
    /// cannot be identified, or a private folder cannot be made in a
    /// directory the application listed. A detected candidate where
    /// that fails is skipped.
    pub(crate) fn build(
        plan: &TempPlan,
        storage: &Arc<dyn Storage>,
        location: &Path,
    ) -> Result<Arc<Tiers>> {
        let db_tmp = location.join(TMP);
        if !storage.allows_temp_locations() || (plan.dirs.is_none() && !plan.detect) {
            return Ok(Tiers::single(storage.clone(), db_tmp));
        }
        let st = rustix::fs::stat(location).map_err(io::Error::from)?;
        let id = format!("{:x}-{:x}", st.st_dev, st.st_ino);
        let db_tier = || Tier {
            dir: db_tmp.clone(),
            storage: storage.clone(),
            ram: false,
            own: false,
            budget: AtomicU64::new(0),
        };
        let mut tiers = Vec::new();
        if let Some(dirs) = &plan.dirs {
            for d in dirs {
                if *d == db_tmp {
                    tiers.push(db_tier());
                    continue;
                }
                let ram = plan.probe.place(d).is_ok_and(|p| p.medium == Medium::Ram);
                tiers.push(Tier {
                    dir: private_dir(d, &id)?,
                    storage: storage.clone(),
                    ram,
                    own: true,
                    budget: AtomicU64::new(0),
                });
            }
        } else {
            let db = plan.probe.place(location).ok();
            let db_medium = db.map_or(Medium::Unknown, |p| p.medium);
            let mut seen: Vec<u64> = db.map(|p| p.dev).into_iter().collect();
            let mut found = Vec::new();
            for c in plan.probe.candidates() {
                let Ok(p) = plan.probe.place(&c) else {
                    continue;
                };
                let faster_disk = p.medium == Medium::Solid && db_medium == Medium::Rotational;
                if seen.contains(&p.dev) || !(p.medium == Medium::Ram || faster_disk) {
                    continue;
                }
                let Ok(dir) = private_dir(&c, &id) else {
                    continue;
                };
                seen.push(p.dev);
                found.push((
                    p.medium,
                    Tier {
                        dir,
                        storage: storage.clone(),
                        ram: p.medium == Medium::Ram,
                        own: true,
                        budget: AtomicU64::new(0),
                    },
                ));
            }
            // Stable: candidates of one class keep their order.
            found.sort_by_key(|(m, _)| *m);
            tiers.extend(found.into_iter().map(|(_, t)| t));
            tiers.push(db_tier());
        }
        // The folders of this database in the other candidates, left by an
        // open that detected them (FR-LIM-008: every file left in the
        // crate's temporary locations is removed at open).
        if let Some(uid) = euid() {
            let roots: Vec<&Path> = tiers
                .iter()
                .filter(|t| t.own)
                .filter_map(|t| t.dir.parent())
                .collect();
            for c in plan.probe.candidates() {
                if !roots.contains(&c.as_path()) {
                    clear_leftovers(&c, &format!("lpg-{id}."), None, uid);
                }
            }
        }
        Ok(Arc::new(Tiers {
            tiers,
            probe: plan.probe.clone(),
            retired: RwLock::new(false),
            resting: Mutex::default(),
        }))
    }

    /// The number of tiers.
    pub(crate) fn len(&self) -> usize {
        self.tiers.len()
    }

    /// The directory of tier `i`.
    pub(crate) fn dir(&self, i: usize) -> &Path {
        &self.tiers[i].dir
    }

    /// Whether tier `i` can take `bytes` more: always for a tier that is
    /// not RAM-backed, whose writes report a full device; for a RAM-backed
    /// one, while its free space less its [`reserve`] holds them.
    ///
    /// PERF: the free space is measured (`statvfs`) only when the tier's
    /// budget is spent; a measurement of headroom `h` (free space less the
    /// reserve) grants `h / 2` bytes, so a tier is measured about
    /// `log2(h / write)` times as it fills, instead of once per write
    /// (rmp #251: 6 802 `statfs` calls in one ALG-153 run at a 4 MiB cap,
    /// strace). Half, not all, of `h` leaves room for other writers of the
    /// file system between two measurements.
    pub(crate) fn room(&self, i: usize, bytes: u64) -> bool {
        let t = &self.tiers[i];
        if !t.ram {
            return true;
        }
        // Relaxed: the budget is a hint bounded by the last measurement;
        // no other memory is published through it.
        // A compare-exchange loop, not `fetch_update`: deprecated in the
        // current toolchain, and its replacement `try_update` is newer
        // than the MSRV.
        let mut b = t.budget.load(Ordering::Relaxed);
        while let Some(left) = b.checked_sub(bytes) {
            match t
                .budget
                .compare_exchange_weak(b, left, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return true,
                Err(now) => b = now,
            }
        }
        // The file system's headroom, bounded by the memory cgroup's,
        // which tmpfs pages are charged to (module documentation).
        let headroom = self
            .probe
            .space(&t.dir)
            .map_or(0, headroom)
            .min(self.probe.memory().map_or(u64::MAX, headroom));
        if headroom < bytes {
            t.budget.store(0, Ordering::Relaxed);
            return false;
        }
        t.budget
            .store(headroom / 2 - bytes.min(headroom / 2), Ordering::Relaxed);
        true
    }

    /// Records that tier `i` reported a full device: its next write
    /// measures its free space again.
    pub(crate) fn full(&self, i: usize) {
        self.tiers[i].budget.store(0, Ordering::Relaxed);
    }

    fn retired(&self) -> RwLockReadGuard<'_, bool> {
        self.retired.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The names in the locations, shared until the guard is dropped.
    ///
    /// # Errors
    ///
    /// `Other` once the open has ended.
    fn names(&self) -> io::Result<RwLockReadGuard<'_, bool>> {
        let r = self.retired();
        if *r {
            return Err(io::Error::other("the database is closed"));
        }
        Ok(r)
    }

    /// Ends the use of the locations by this open, while files of it still
    /// exist: a stream held past `close` owns its spill files. Another open
    /// of the database, in this process or another, gives the same names to
    /// files of its own, so the files are removed now, before `LOCK` is
    /// released, and their owners then create, open and remove nothing. The
    /// space of a removed file is free once its owner drops its handle. A
    /// removal that fails leaves a file the next open removes. A file at rest
    /// is opened first, so that its owner reads it all the same; one that
    /// cannot be opened, as past the limit of open files, is lost to it. The
    /// folders are listed before that: a list needs a descriptor, which the
    /// files opened may have used up, and a removal none (rmp #642).
    pub(crate) fn retire(&self) {
        let mut retired = self.retired.write().unwrap_or_else(PoisonError::into_inner);
        *retired = true;
        let names: Vec<_> = self
            .tiers
            .iter()
            .map(|t| t.storage.list(&t.dir).unwrap_or_default())
            .collect();
        for (path, (tier, file)) in self.resting().iter_mut() {
            if file.is_none() {
                *file = self.tiers[*tier].storage.open(path).ok().map(Arc::from);
            }
        }
        for (t, names) in self.tiers.iter().zip(names) {
            for name in names {
                let _ = t.storage.remove(&t.dir.join(name));
            }
            if t.own {
                let _ = std::fs::remove_dir(&t.dir);
            }
        }
    }

    /// Creates the new file `path` in tier `i`.
    pub(crate) fn create(&self, i: usize, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        let _names = self.names()?;
        let t = &self.tiers[i];
        if !t.own {
            return t.storage.create(path);
        }
        create_private(path)?;
        t.storage.open(path).inspect_err(|_| {
            let _ = t.storage.remove(path);
        })
    }

    /// Opens the file `path` of tier `i` again.
    pub(crate) fn open(&self, i: usize, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        let _names = self.names()?;
        self.tiers[i].storage.open(path)
    }

    fn resting(&self) -> MutexGuard<'_, HashMap<PathBuf, Resting>> {
        self.resting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes note that the owner of the file `path` of tier `i` drops its
    /// handle and reads the file with [`Tiers::open_resting`], past the end
    /// of the open too. `false` when that has come: the owner keeps it.
    pub(super) fn rest(&self, i: usize, path: &Path) -> bool {
        let retired = self.retired();
        if !*retired {
            self.resting().insert(path.to_path_buf(), (i, None));
        }
        !*retired
    }

    /// Opens the file `path` of tier `i`, at rest or closed, for one read.
    pub(super) fn open_resting(&self, i: usize, path: &Path) -> io::Result<Arc<dyn StorageFile>> {
        let retired = self.retired();
        if !*retired {
            return self.tiers[i].storage.open(path).map(Arc::from);
        }
        let file = self.resting().get(path).and_then(|(_, f)| f.clone());
        file.ok_or_else(|| io::Error::other("the database is closed"))
    }

    /// Removes the file `path` of tier `i`; nothing once the open has
    /// ended, which removed it.
    pub(crate) fn remove(&self, i: usize, path: &Path) -> io::Result<()> {
        let retired = self.retired();
        self.resting().remove(path);
        if *retired {
            return Ok(());
        }
        self.tiers[i].storage.remove(path)
    }
}

impl Drop for Tiers {
    /// Removes the private folders of this open, empty once every spill
    /// file is dropped; `rmdir` fails, harmlessly, on anything else.
    /// [`Tiers::retire`] has done it if it ran.
    fn drop(&mut self) {
        if *self.retired() {
            return;
        }
        for t in self.tiers.iter().filter(|t| t.own) {
            let _ = std::fs::remove_dir(&t.dir);
        }
    }
}

/// Creates the empty file `path`, mode `0600`, never through a symbolic
/// link (`O_CREAT | O_EXCL | O_NOFOLLOW`), and closes it: the storage
/// then opens it ([`Tiers::create`]).
fn create_private(path: &Path) -> io::Result<()> {
    rustix::fs::openat(
        CWD,
        path,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?;
    Ok(())
}

/// Makes this open's private folder `lpg-<id>.<pid>` in `root`, mode
/// `0700`, and removes the folders `lpg-<id>.*` that earlier processes
/// left there (module documentation). A name taken by anything else gets
/// a suffix `-<n>`; after 8 the root is refused.
fn private_dir(root: &Path, id: &str) -> io::Result<PathBuf> {
    let rootfd = rustix::fs::openat(
        CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let prefix = format!("lpg-{id}.");
    let pid = std::process::id();
    let mut own = None;
    for n in 0..8u32 {
        let name = if n == 0 {
            format!("{prefix}{pid}")
        } else {
            format!("{prefix}{pid}-{n}")
        };
        match rustix::fs::mkdirat(&rootfd, name.as_str(), Mode::RWXU) {
            Ok(()) => {
                own = Some(name);
                break;
            }
            Err(rustix::io::Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
    }
    let own = own.ok_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists))?;
    // The folder just made is this process's user's.
    let uid = rustix::fs::statat(&rootfd, own.as_str(), AtFlags::SYMLINK_NOFOLLOW)?.st_uid;
    clear_in(&rootfd, &prefix, Some(&own), uid);
    Ok(root.join(own))
}

/// The effective user of the process, from `/proc/self/status` (`Uid:`,
/// second field); `None` if it cannot be read.
fn euid() -> Option<u32> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = s.lines().find_map(|l| l.strip_prefix("Uid:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// Removes the folders `<prefix>*` of `root` that belong to `uid`, but
/// `keep` ([`remove_leftover`]); nothing if `root` cannot be opened.
fn clear_leftovers(root: &Path, prefix: &str, keep: Option<&str>, uid: u32) {
    if let Ok(fd) = rustix::fs::openat(
        CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        clear_in(&fd, prefix, keep, uid);
    }
}

/// [`clear_leftovers`] in the open directory `rootfd`.
fn clear_in(rootfd: &impl rustix::fd::AsFd, prefix: &str, keep: Option<&str>, uid: u32) {
    let Ok(dir) = Dir::read_from(rootfd) else {
        return;
    };
    let stale: Vec<CString> = dir
        .filter_map(|e| e.ok().map(|e| e.file_name().to_owned()))
        .filter(|n| {
            let b = n.as_bytes();
            b.starts_with(prefix.as_bytes()) && keep.is_none_or(|k| b != k.as_bytes())
        })
        .collect();
    for name in &stale {
        remove_leftover(rootfd, name, uid);
    }
}

/// Empties and removes the folder `name` of `root`, without following a
/// symbolic link and only if it belongs to `uid`. Errors are ignored: a
/// folder left behind holds no database state.
fn remove_leftover(root: &impl rustix::fd::AsFd, name: &CString, uid: u32) {
    let Ok(fd) = rustix::fs::openat(
        root,
        name.as_c_str(),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return;
    };
    if rustix::fs::fstat(&fd).map_or(true, |st| st.st_uid != uid) {
        return;
    }
    if let Ok(dir) = Dir::read_from(&fd) {
        for e in dir.flatten() {
            let n = e.file_name();
            if n != c"." && n != c".." {
                let _ = rustix::fs::unlinkat(&fd, n, AtFlags::empty());
            }
        }
    }
    let _ = rustix::fs::unlinkat(root, name.as_c_str(), AtFlags::REMOVEDIR);
}

#[cfg(test)]
mod tests;
