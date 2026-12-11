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
use crate::storage::engine::Core;
use crate::storage::fault::FaultStorage;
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
            next_db: 0,
            next_storage: 0,
            violations: Arc::new(Violations::default()),
            handles: Arc::new(Handles::new(HANDLE_LIMIT)),
            lab: None,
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

    /// The end-of-test checks, in order; each fails the test with its own
    /// message: the spawned threads are joined and none panicked; no
    /// storage contract was violated (`AssertingStorage`); no framework
    /// database or engine is open; each framework engine's accountant is
    /// at zero; no framework database's `tmp/` holds a spill file; once the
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
        for (location, storage) in &self.life.storages {
            // Through the storage: a file removed through `FaultStorage`
            // stays on disk under a hidden backup name until its directory
            // is synced, which the crate never does for `tmp/`.
            let tmp = location.join(crate::storage::spill::TMP);
            let names: Vec<String> = crate::storage::Storage::list(&**storage, &tmp)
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
        // The storages hold their files' descriptors.
        self.life.storages.clear();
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
                let new: Vec<String> = threads()
                    .into_iter()
                    .filter(|(tid, _)| !before.contains_key(tid))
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
        self.life.remove_dirs(self.config.leave_temp);
        self.life.finished = true;
    }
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
            self.life.remove_dirs(self.config.leave_temp);
        }
    }
}
