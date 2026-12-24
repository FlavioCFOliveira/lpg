//! The lifecycle of a test (TS-30 Test framework, Lifecycle; rmp #99): its
//! directories, its threads and the checks at its end.
//!
//! Lucene's `LuceneTestCase` rules are the model (Lucene @ `3d903e3`,
//! Apache-2.0): `TemporaryFilesSupplier` creates the temporary directories,
//! randomizedtesting's `ThreadLeakControl` fails a test that leaves a thread
//! running, an uncaught exception of a child thread fails the test
//! (`RandomizedRunner.java:124` @ `73e83d1`), and `MockDirectoryWrapper.close`
//! fails a test that leaves a file open. Two rules differ from Lucene's:
//!
//! - The temporary directory is removed after a failure too (user decision
//!   2026-12-11, `CLAUDE.md` "RAM space discipline"); `LPG_TEST_LEAVE_TEMP=1`
//!   keeps it. The evidence of a failure comes from re-running its seed.
//! - The thread and descriptor checks compare the whole process, so they
//!   run only when the process runs one test at a time (Lucene runs one
//!   suite at a time per JVM): threads under nextest or libtest with one
//!   test thread, descriptors under nextest (`NEXTEST`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Weak;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rand::rngs::ChaCha8Rng;

use super::random::{Config, TestContext, format_seed};
use super::storage::{HANDLE_LIMIT, Handles, Violations};
use crate::storage::Storage;
use crate::storage::engine::{CONTROL, Core, Engine};
use crate::storage::fault::{Crash, FaultStorage};
use crate::storage::memory::MemoryAccountant;
use crate::sync::Arc;

/// The unwinding payload of a test that does not run here, as Lucene's
/// `assumeTrue`: the runner catches it, prints `SKIPPED <reason>` and
/// passes the test. Raised with [`std::panic::resume_unwind`], which does
/// not call the panic hook.
pub(crate) struct Skip(pub(crate) String);

/// Ends the current test as skipped with `reason`.
pub(crate) fn skip(reason: &str) -> ! {
    std::panic::resume_unwind(Box::new(Skip(reason.to_owned())))
}

/// How long the thread check waits for threads that are ending: a joined
/// thread stays listed in `/proc/self/task` for a short time after the
/// join returns (it leaves the list in `release_task`, after the futex
/// wake that ends `pthread_join`; Linux `kernel/exit.c`).
const THREAD_GRACE: Duration = Duration::from_secs(2);

/// An engine opened through the framework.
pub(crate) struct EngineEntry {
    pub(crate) location: PathBuf,
    pub(crate) core: Weak<Core>,
    pub(crate) accountant: Arc<MemoryAccountant>,
}

/// The resources and snapshots of one run.
pub(crate) struct Life {
    threads: Option<BTreeMap<u32, String>>,
    fds: Option<BTreeMap<String, String>>,
    temp: Option<PathBuf>,
    persistent: Option<PathBuf>,
    spawned: Vec<(String, JoinHandle<()>)>,
    /// Each framework database's location, with a probe that tells
    /// whether it is still open.
    pub(crate) databases: Vec<(PathBuf, Box<dyn Fn() -> bool>)>,
    pub(crate) engines: Vec<EngineEntry>,
    /// The storage of each database location, so a reopen goes through
    /// the same `FaultStorage`.
    pub(crate) storages: BTreeMap<PathBuf, Arc<FaultStorage>>,
    /// The storage of each dataset database location, a stack without the
    /// `FaultStorage` top ([`TestContext::new_dataset_database`], rmp #109
    /// DECISION 1211).
    ///
    /// [`TestContext::new_dataset_database`]: super::random::TestContext::new_dataset_database
    pub(crate) plain_storages: BTreeMap<PathBuf, Arc<dyn Storage>>,
    pub(crate) next_db: u32,
    /// Storages made by `new_storage` so far.
    pub(crate) next_storage: u32,
    /// The contract violations of the run's [`AssertingStorage`]s.
    ///
    /// [`AssertingStorage`]: super::storage::AssertingStorage
    pub(crate) violations: Arc<Violations>,
    /// The open handles of the run's [`HandleTrackingStorage`]s.
    ///
    /// [`HandleTrackingStorage`]: super::storage::HandleTrackingStorage
    pub(crate) handles: Arc<Handles>,
    /// The lab variable and directory `persistent_dir` used, which the
    /// reproduce command carries.
    pub(crate) lab: Option<(&'static str, PathBuf)>,
    /// The database locations the check on close has checked.
    pub(crate) close_done: std::collections::BTreeSet<PathBuf>,
    /// The crash mode of the check on close, when a test pins it; else
    /// each database's mode is drawn from `ctx.stream("check-on-close-<n>")`.
    pub(crate) close_crash: Option<Crash>,
    /// Trees a test created outside the catalog in the database at a
    /// location, which the integrity check of the check on close accepts
    /// ([`TestContext::raw_trees_on_close`]).
    pub(crate) close_raw: BTreeMap<PathBuf, Vec<u64>>,
    /// The workload step log (rmp #105), printed with the failure output.
    pub(crate) step_log: Vec<String>,
    /// The failing `shuttle` schedule (rmp #106), printed with the failure
    /// output.
    pub(crate) schedule: Option<String>,
    finished: bool,
}

/// The threads of this process by thread id, with their names, from
/// `/proc/self/task/*/comm`.
pub(crate) fn threads() -> BTreeMap<u32, String> {
    let mut out = BTreeMap::new();
    let Ok(dir) = std::fs::read_dir("/proc/self/task") else {
        return out;
    };
    for entry in dir.flatten() {
        let Some(tid) = entry.file_name().to_str().and_then(|t| t.parse().ok()) else {
            continue;
        };
        // A thread may end between the listing and the read.
        if let Ok(name) = std::fs::read_to_string(entry.path().join("comm")) {
            out.insert(tid, name.trim_end().to_owned());
        }
    }
    out
}

/// The open descriptors of this process with their targets, from
/// `/proc/self/fd`, without the descriptor of the listing itself.
pub(crate) fn fds() -> BTreeMap<String, String> {
    let listing = format!("/proc/{}/fd", std::process::id());
    let mut out = BTreeMap::new();
    let Ok(dir) = std::fs::read_dir("/proc/self/fd") else {
        return out;
    };
    for entry in dir.flatten() {
        let target = std::fs::read_link(entry.path())
            .map_or_else(|_| String::new(), |p| p.display().to_string());
        if target == listing {
            continue;
        }
        out.insert(entry.file_name().to_string_lossy().into_owned(), target);
    }
    out
}

/// Removes `dir` and its content; a failure is printed, not raised, since
/// it may happen while the test unwinds.
fn remove(dir: &Path) {
    if let Err(e) = std::fs::remove_dir_all(dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("NOTE: could not remove {}: {e}", dir.display());
    }
}

/// A new directory `<base>/<name>`, or `<name>-<n>` when that exists.
fn create_unique(base: &Path, name: &str) -> PathBuf {
    std::fs::create_dir_all(base).unwrap_or_else(|e| panic!("create {}: {e}", base.display()));
    for n in 0u32.. {
        let dir = if n == 0 {
            base.join(name)
        } else {
            base.join(format!("{name}-{n}"))
        };
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => panic!("create {}: {e}", dir.display()),
        }
    }
    unreachable!("u32 names exhausted")
}

impl Life {
    /// The lifecycle of a run starting now: its snapshots of the threads
    /// and descriptors, when the process runs one test at a time.
    pub(crate) fn start(config: &Config) -> Life {
        Life {
            threads: config.one_test.then(threads),
            fds: config.nextest.then(fds),
            temp: None,
            persistent: None,
            spawned: Vec::new(),
            databases: Vec::new(),
            engines: Vec::new(),
            storages: BTreeMap::new(),
            plain_storages: BTreeMap::new(),
            next_db: 0,
            next_storage: 0,
            violations: Arc::new(Violations::default()),
            handles: Arc::new(Handles::new(HANDLE_LIMIT)),
            lab: None,
            close_done: std::collections::BTreeSet::new(),
            close_crash: None,
            close_raw: BTreeMap::new(),
            step_log: Vec::new(),
            schedule: None,
            finished: false,
        }
    }

    /// Removes the directories, or keeps them under `LPG_TEST_LEAVE_TEMP`
    /// and prints their paths.
    fn remove_dirs(&mut self, leave: bool) {
        for dir in [self.temp.take(), self.persistent.take()]
            .into_iter()
            .flatten()
        {
            if leave {
                eprintln!("NOTE: LPG_TEST_LEAVE_TEMP kept {}", dir.display());
            } else {
                remove(&dir);
            }
        }
    }
}

impl TestContext {
    /// The name of this run's directories: the test path with `.` for
    /// `::`, and the run seed.
    fn dir_name(&self) -> String {
        format!(
            "{}-{}",
            self.path.replace("::", "."),
            format_seed(self.run_seed)
        )
    }

    /// This run's directory under [`super::GRAPH_DIR`]
    /// (`/tmp/lpgram/<test>-<seed>`), created on first use. It is removed
    /// when the test ends, after a failure too, unless
    /// `LPG_TEST_LEAVE_TEMP=1`, which keeps it and prints its path.
    ///
    /// # Panics
    ///
    /// If the directory cannot be created.
    pub(crate) fn temp_dir(&mut self) -> &Path {
        if self.life.temp.is_none() {
            let name = self.dir_name();
            self.life.temp = Some(create_unique(super::graph_base(), &name));
        }
        self.life.temp.as_deref().expect("created above")
    }

    /// A directory under `LPG_LAB_EXT4` or `LPG_LAB_XFS`, for a test that
    /// needs a real `fsync`; a seeded choice when both are set. Removed as
    /// [`TestContext::temp_dir`] is. Without either variable the test
    /// prints `SKIPPED persistent-storage` and ends. The variable used and
    /// its value join the reproduce command, so that the command runs the
    /// test on the same directory instead of skipping it.
    ///
    /// # Panics
    ///
    /// If the directory cannot be created.
    pub(crate) fn persistent_dir(&mut self) -> &Path {
        if self.life.persistent.is_none() {
            let labs = self.config.labs.clone();
            if labs.is_empty() {
                skip("persistent-storage");
            }
            let mut rng = self.stream("persistent");
            let (var, lab) = &labs[rand::RngExt::random_range(&mut rng, 0..labs.len())];
            let name = self.dir_name();
            self.life.persistent = Some(create_unique(lab, &name));
            self.life.lab = Some((var, lab.clone()));
        }
        self.life.persistent.as_deref().expect("created above")
    }

    /// Starts a thread named `label` with the stream `ctx.stream(label)`.
    /// It is joined when the test ends; its panic fails the test and names
    /// `label`. The thread's name also carries the seed, so its panic
    /// message shows it.
    ///
    /// # Panics
    ///
    /// If the thread cannot be started.
    pub(crate) fn spawn<F>(&mut self, label: &str, f: F)
    where
        F: FnOnce(ChaCha8Rng) + Send + 'static,
    {
        let rng = self.stream(label);
        let handle = std::thread::Builder::new()
            .name(format!("{label} seed={}", self.seed_text()))
            .spawn(move || f(rng))
            .expect("start a test thread");
        self.life.spawned.push((label.to_owned(), handle));
    }

    /// Joins the threads [`TestContext::spawn`] started so far, as the end
    /// of the test does, for a test that checks their effects before it
    /// ends.
    ///
    /// # Panics
    ///
    /// If one of them panicked, naming each one that did and its message.
    pub(crate) fn join_spawned(&mut self) {
        let seed = self.seed_text();
        let mut panicked = Vec::new();
        for (label, handle) in std::mem::take(&mut self.life.spawned) {
            if let Err(payload) = handle.join() {
                panicked.push(format!("`{label}`: {}", payload_text(&*payload)));
            }
        }
        assert!(
            panicked.is_empty(),
            "a thread spawned by the test panicked (seed {seed}): {}",
            panicked.join("; ")
        );
    }

    /// The check on close (TS-30 Workload driver; rmp #105) of every
    /// framework database not checked yet, as Lucene's
    /// `MockDirectoryWrapper.close` crashes the directory's unsynced files
    /// and runs `CheckIndex` (Lucene @ `3d903e3`, Apache-2.0,
    /// `lucene/test-framework/src/java/org/apache/lucene/tests/store/MockDirectoryWrapper.java:855-1000`).
    /// The end of every test runs it, after every framework database has
    /// closed; a test may run it earlier, with its databases closed, to
    /// see its failures. Each database is checked once. For each one:
    ///
    /// 1. its faults are cleared ([`FaultStorage::clear_faults`]);
    /// 2. the reference: the files as the test left them, read through
    ///    its `FaultStorage` (so unsynced writes included), are copied
    ///    aside, opened without `FaultStorage`, and their state read
    ///    ([`super::model::DbState`]);
    /// 3. its `FaultStorage` crashes in a seeded mode
    ///    ([`Crash::DropAll`], [`Crash::KeepRandom`] or [`Crash::Tear`],
    ///    from `ctx.stream("check-on-close-<n>")`), unless the test pinned
    ///    one ([`Life::close_crash`]);
    /// 4. it reopens through the same storage, the integrity check
    ///    passes, its state equals the reference, it closes, and its
    ///    memory accountant is at zero.
    ///
    /// A clean close acknowledges every commit, so the state after the
    /// crash must hold all of them: the prefix of acknowledged commits that
    /// includes every one. A location that holds no `CONTROL` (a create
    /// that failed) holds no database and is skipped.
    ///
    /// Returns one message per database that failed.
    pub(crate) fn check_on_close(&mut self) -> Vec<String> {
        let pending: Vec<(PathBuf, Closing)> = self
            .life
            .storages
            .iter()
            .map(|(l, s)| (l.clone(), Closing::Fault(s.clone())))
            .chain(
                self.life
                    .plain_storages
                    .iter()
                    .map(|(l, s)| (l.clone(), Closing::Plain(s.clone()))),
            )
            .filter(|(l, _)| !self.life.close_done.contains(l))
            .collect();
        let mut failures = Vec::new();
        for (location, storage) in pending {
            self.life.close_done.insert(location.clone());
            let n = self.life.close_done.len();
            if let Err(e) = self.check_one_on_close(&location, &storage, n) {
                failures.push(format!("{}: {e}", location.display()));
            }
        }
        failures
    }

    /// Declares `trees` of the database at `location` raw: created outside
    /// the catalog, as `Engine::check_integrity_except` takes them, so that
    /// the integrity check of the check on close accepts them.
    pub(crate) fn raw_trees_on_close(&mut self, location: &Path, trees: &[u64]) {
        self.life
            .close_raw
            .entry(location.to_path_buf())
            .or_default()
            .extend_from_slice(trees);
    }

    /// The check on close of the closed framework database at `location`
    /// now, for a test that is done with it; its storage and directory are
    /// then removed (`CLAUDE.md`, RAM space discipline).
    ///
    /// # Errors
    ///
    /// The check's failure.
    ///
    /// # Panics
    ///
    /// If `location` is not a framework database or was checked already.
    pub(crate) fn check_on_close_of(&mut self, location: &Path) -> Result<(), String> {
        let storage = match self.life.storages.get(location) {
            Some(s) => Closing::Fault(s.clone()),
            None => Closing::Plain(
                self.life
                    .plain_storages
                    .get(location)
                    .cloned()
                    .unwrap_or_else(|| {
                        panic!("{} is not a framework database", location.display())
                    }),
            ),
        };
        assert!(
            self.life.close_done.insert(location.to_path_buf()),
            "{} was checked already",
            location.display()
        );
        let n = self.life.close_done.len();
        let r = self.check_one_on_close(location, &storage, n);
        drop(storage);
        self.life.storages.remove(location);
        self.life.plain_storages.remove(location);
        remove(location);
        r.map_err(|e| format!("the check on close of {}: {e}", location.display()))
    }

    fn check_one_on_close(
        &mut self,
        location: &Path,
        storage: &Closing,
        n: usize,
    ) -> Result<(), String> {
        let storage = match storage {
            Closing::Fault(s) => s,
            Closing::Plain(s) => return self.check_plain_on_close(location, s),
        };
        storage.clear_faults();
        let names = storage
            .list(location)
            .map_err(|e| format!("list the location: {e}"))?;
        if !names.iter().any(|name| name == CONTROL) {
            return Ok(());
        }
        let mut rng = self.stream(&format!("check-on-close-{n}"));
        let drawn = match rand::RngExt::random_range(&mut rng, 0..3u8) {
            0 => Crash::DropAll,
            1 => Crash::KeepRandom {
                seed: rand::RngExt::random(&mut rng),
            },
            _ => Crash::Tear {
                seed: rand::RngExt::random(&mut rng),
            },
        };
        let crash = self.life.close_crash.unwrap_or(drawn);
        let env = self.env().clone();
        // Never below 16 MiB: the check must not fail for a cap the
        // test's own workload never needed to reopen with.
        let cap = env.cap.max(16 << 20);
        let tuning = env.tuning.tuning();
        let copy = self.temp_dir().join(format!("check-on-close-{n}"));
        let reference = (|| {
            copy_current(storage, location, &copy)?;
            let e = Engine::open_tuned(
                &copy,
                super::no_flush(),
                cap,
                Arc::new(super::env::NullSink),
                tuning,
            )
            .map_err(|e| format!("open the copy of the files the test left: {e}"))?;
            let state = super::model::DbState::read(&e);
            e.close()
                .map_err(|e| format!("close the copy of the files the test left: {e}"))?;
            state.map_err(|e| format!("read the files the test left: {e}"))
        })();
        remove(&copy);
        let reference = reference?;
        storage
            .crash(crash)
            .map_err(|e| format!("crash {crash:?}: {e}"))?;
        let e = Engine::open_tuned(
            location,
            storage.clone(),
            cap,
            Arc::new(super::env::NullSink),
            tuning,
        )
        .map_err(|e| format!("reopen after the crash {crash:?}: {e}"))?;
        let accountant = e.core().accountant.clone();
        let raw = self
            .life
            .close_raw
            .get(location)
            .cloned()
            .unwrap_or_default();
        let checked = (|| {
            let problems = e
                .check_integrity_except(&raw)
                .map_err(|e| format!("integrity check after the crash {crash:?}: {e}"))?;
            if !problems.is_empty() {
                return Err(format!(
                    "integrity check after the crash {crash:?}: {problems:?}"
                ));
            }
            let state = super::model::DbState::read(&e)
                .map_err(|e| format!("read after the crash {crash:?}: {e}"))?;
            match reference.diff(&state) {
                Some(d) => Err(format!(
                    "after the crash {crash:?} the state is not the state the test left: {d}"
                )),
                None => Ok(()),
            }
        })();
        let closed = e
            .close()
            .map_err(|e| format!("close after the crash {crash:?}: {e}"));
        checked?;
        closed?;
        let used = accountant.used();
        if used != 0 {
            return Err(format!(
                "the memory accountant holds {used} bytes after the close of the check"
            ));
        }
        Ok(())
    }

    /// The check on close of a dataset database, whose storage has no
    /// `FaultStorage` to crash (rmp #109 DECISION 1211): it reopens through
    /// the same storage, the integrity check passes, it closes, and its
    /// memory accountant is at zero, as Lucene's `Test2BPoints` runs
    /// `TestUtil.checkIndex` on its plain `FSDirectory` (Lucene @
    /// `3d903e3`, `index/Test2BPoints.java:43, 87`). Without a crash, the
    /// state comparison of [`TestContext::check_on_close`] would compare
    /// two opens of the same files, so it is left out. A location that
    /// holds no `CONTROL` holds no database and is skipped.
    fn check_plain_on_close(
        &mut self,
        location: &Path,
        storage: &Arc<dyn Storage>,
    ) -> Result<(), String> {
        let names = storage
            .list(location)
            .map_err(|e| format!("list the location: {e}"))?;
        if !names.iter().any(|name| name == CONTROL) {
            return Ok(());
        }
        let env = self.env().clone();
        let cap = env.cap.max(16 << 20);
        let e = Engine::open_tuned(
            location,
            storage.clone(),
            cap,
            Arc::new(super::env::NullSink),
            env.tuning.tuning(),
        )
        .map_err(|e| format!("reopen: {e}"))?;
        let accountant = e.core().accountant.clone();
        let raw = self
            .life
            .close_raw
            .get(location)
            .cloned()
            .unwrap_or_default();
        let checked = e
            .check_integrity_except(&raw)
            .map_err(|e| format!("integrity check after the reopen: {e}"))
            .and_then(|problems| {
                if problems.is_empty() {
                    Ok(())
                } else {
                    Err(format!("integrity check after the reopen: {problems:?}"))
                }
            });
        let closed = e
            .close()
            .map_err(|e| format!("close after the reopen: {e}"));
        checked?;
        closed?;
        let used = accountant.used();
        if used != 0 {
            return Err(format!(
                "the memory accountant holds {used} bytes after the close of the check"
            ));
        }
        Ok(())
    }

    /// The end-of-test checks, in order; each fails the test with its own
    /// message: the spawned threads are joined and none panicked; no
    /// storage contract was violated (`AssertingStorage`); no framework
    /// database or engine is open; each framework engine's accountant is
    /// at zero; no framework database's `tmp/` holds a spill file; the
    /// check on close passes for every framework database
    /// ([`TestContext::check_on_close`]), whose reopen empties `tmp/`, so
    /// it comes after; once the
    /// framework has dropped its storages, no storage handle is open
    /// (`HandleTrackingStorage`); then the directories are removed; no
    /// thread the test started is alive; no descriptor the test opened is
    /// open.
    ///
    /// # Panics
    ///
    /// On the first failed check, with its message.
    pub(crate) fn finish(&mut self) {
        let seed = self.seed_text();
        self.join_spawned();
        let violations = self.life.violations.all();
        assert!(
            violations.is_empty(),
            "a storage contract was violated during the test (seed {seed}):\n{}",
            violations.join("\n")
        );
        for (location, open) in &self.life.databases {
            assert!(
                !open(),
                "a database opened through the framework is still open at the end of the test \
                 (seed {seed}): {}; close it",
                location.display()
            );
        }
        for e in &self.life.engines {
            assert!(
                e.core.strong_count() == 0,
                "an engine opened through the framework is still open at the end of the test \
                 (seed {seed}): {}; close it",
                e.location.display()
            );
        }
        for e in &self.life.engines {
            let used = e.accountant.used();
            assert!(
                used == 0,
                "the memory accountant of the engine at {} holds {used} bytes after it closed \
                 (seed {seed})",
                e.location.display()
            );
        }
        let all = self
            .life
            .storages
            .iter()
            .map(|(l, s)| (l, &**s as &dyn Storage))
            .chain(self.life.plain_storages.iter().map(|(l, s)| (l, &**s)));
        for (location, storage) in all {
            // Through the storage: a file removed through `FaultStorage`
            // stays on disk under a hidden backup name until its directory
            // is synced, which the crate never does for `tmp/`.
            let tmp = location.join(crate::storage::spill::TMP);
            let names: Vec<String> = storage
                .list(&tmp)
                .map(|names| {
                    names
                        .into_iter()
                        .map(|n| n.to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            assert!(
                names.is_empty(),
                "the spill folder {} holds files at the end of the test (seed {seed}): {names:?}",
                tmp.display()
            );
        }
        let failures = self.check_on_close();
        assert!(
            failures.is_empty(),
            "the check on close failed (seed {seed}):\n{}",
            failures.join("\n")
        );
        let violations = self.life.violations.all();
        assert!(
            violations.is_empty(),
            "a storage contract was violated during the check on close (seed {seed}):\n{}",
            violations.join("\n")
        );
        // The storages hold their files' descriptors.
        self.life.storages.clear();
        self.life.plain_storages.clear();
        self.life.engines.clear();
        self.life.databases.clear();
        let leaks = self.life.handles.leaks();
        assert!(
            leaks.is_empty(),
            "storage handles opened by the test are still open at its end (seed {seed}): {} \
             open:\n{}",
            leaks.len(),
            leaks.join("\n")
        );
        self.life.remove_dirs(self.config.leave_temp);
        if let Some(before) = &self.life.threads {
            let deadline = Instant::now() + THREAD_GRACE;
            loop {
                // The worker pool lives as long as the process
                // (`crate::workers`, rmp #241): its threads are
                // created once, by whichever test runs a parallel call
                // first, and are not a leak. Nor are the request threads
                // (`crate::api`, rmp #410), which idle for 10 s.
                let new: Vec<String> = threads()
                    .into_iter()
                    .filter(|(tid, name)| {
                        !before.contains_key(tid)
                            && !name.starts_with("lpg-worker-")
                            && !name.starts_with("lpg-request")
                    })
                    .map(|(tid, name)| format!("{name} ({tid})"))
                    .collect();
                if new.is_empty() {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "threads started by the test are still alive at its end (seed {seed}): \
                     {new:?}"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        if let Some(before) = &self.life.fds {
            let new: Vec<String> = fds()
                .into_iter()
                .filter(|(fd, target)| before.get(fd) != Some(target))
                .map(|(fd, target)| format!("{fd} -> {target}"))
                .collect();
            assert!(
                new.is_empty(),
                "descriptors opened by the test are still open at its end (seed {seed}): {new:?}"
            );
        }
        self.life.finished = true;
    }

    /// The end of a skipped run: its directories are removed.
    pub(crate) fn finish_skipped(&mut self) {
        self.life.spawned.clear();
        self.life.storages.clear();
        self.life.plain_storages.clear();
        self.life.remove_dirs(self.config.leave_temp);
        self.life.finished = true;
    }
}

/// The data ranges `[start, end)` of the file at `path` below `len`, from
/// `lseek` with `SEEK_DATA` and `SEEK_HOLE`; the whole file where those
/// fail.
fn data_ranges(path: &Path, len: u64) -> Vec<(u64, u64)> {
    use rustix::fs::{SeekFrom, seek};
    let Ok(f) = std::fs::File::open(path) else {
        return vec![(0, len)];
    };
    let mut out = Vec::new();
    let mut at = 0;
    while at < len {
        let start = match seek(&f, SeekFrom::Data(at)) {
            Ok(p) => p,
            // ENXIO: no data after `at`.
            Err(rustix::io::Errno::NXIO) => break,
            Err(_) => return vec![(0, len)],
        };
        if start >= len {
            break;
        }
        let end = seek(&f, SeekFrom::Hole(start)).map_or(len, |e| e.min(len));
        out.push((start, end));
        at = end;
    }
    out
}

/// The storage of a database the check on close checks.
enum Closing {
    /// A framework database's, topped by a `FaultStorage`.
    Fault(Arc<FaultStorage>),
    /// A dataset database's, without one.
    Plain(Arc<dyn Storage>),
}

/// Copies the files of the database at `location` as `storage` shows
/// them (unsynced writes included) into the new directory `to`; each
/// subdirectory becomes an empty one (the spill folder, whose files every
/// open removes). Only the wrapped files' data ranges and the unsynced
/// ranges are read: the holes of a sparse file (the 64 MiB first extent of
/// a data file, TS-05) read as zeros and stay holes.
fn copy_current(storage: &FaultStorage, location: &Path, to: &Path) -> Result<(), String> {
    use crate::storage::Storage as _;
    use std::os::unix::fs::FileExt as _;
    const BLOCK: u64 = 1 << 20;
    std::fs::create_dir(to).map_err(|e| format!("create {}: {e}", to.display()))?;
    let names = storage
        .list(location)
        .map_err(|e| format!("list {}: {e}", location.display()))?;
    let mut buf = Vec::new();
    for name in names {
        let from = location.join(&name);
        let dest = to.join(&name);
        let meta = std::fs::metadata(&from).map_err(|e| format!("stat {}: {e}", from.display()))?;
        if meta.is_dir() {
            std::fs::create_dir(&dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
            continue;
        }
        let file = storage
            .open(&from)
            .map_err(|e| format!("open {}: {e}", from.display()))?;
        let len = file
            .len()
            .map_err(|e| format!("length of {}: {e}", from.display()))?;
        let mut ranges = data_ranges(&from, len);
        ranges.extend(storage.unsynced_ranges(&from));
        ranges.sort_unstable();
        let out =
            std::fs::File::create(&dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
        let mut done = 0u64;
        for (start, end) in ranges {
            let mut at = start.max(done);
            let end = end.min(len);
            while at < end {
                let n = (end - at).min(BLOCK);
                buf.resize(usize::try_from(n).expect("a block fits usize"), 0);
                let got = file
                    .read_at(&mut buf, at)
                    .map_err(|e| format!("read {}: {e}", from.display()))?;
                buf[got..].fill(0);
                // Zeros stay a hole (a WAL segment is zero-filled, TS-09).
                if buf.iter().any(|&b| b != 0) {
                    out.write_all_at(&buf, at)
                        .map_err(|e| format!("write {}: {e}", dest.display()))?;
                }
                at += n;
            }
            done = done.max(end);
        }
        out.set_len(len)
            .map_err(|e| format!("set the length of {}: {e}", dest.display()))?;
    }
    Ok(())
}

/// The message of a panic payload.
pub(crate) fn payload_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "a non-text panic payload".to_owned()
    }
}

impl Drop for TestContext {
    /// The failure output while the test panics (TS-30 Failure output),
    /// then the directories' removal. A spawned thread still running is
    /// left: joining it could wait forever on the test that failed.
    fn drop(&mut self) {
        if std::thread::panicking() {
            super::runner::print_failure(self);
        }
        if !self.life.finished {
            self.life.spawned.clear();
            self.life.storages.clear();
            self.life.plain_storages.clear();
            self.life.remove_dirs(self.config.leave_temp);
        }
    }
}
