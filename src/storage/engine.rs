//! Create, open, close and drop of a database location (TS-02, TS-05,
//! TS-11, TS-13, TS-27, TS-28).
//!
//! An [`Engine`] is one open database. Its [`Core`] holds `LOCK` for its
//! whole life, the `CONTROL` file, the data file, the buffer pool, the
//! memory accountant, the unusable latch, the trees, the WAL and the
//! checkpoint state; the WAL writer thread `lpg-wal`, the checkpointer
//! thread `lpg-checkpoint`, the garbage collector `lpg-gc` and the buffer
//! cleaner `lpg-cleaner` share it. The memory cap is a required argument
//! of both [`Engine::create`] and [`Engine::open`]; there is no default
//! (FR-LIM-003).
//!
//! - **Open** runs TS-13 steps 1–3 here, steps 4–6 in [`super::recovery`]
//!   (pass 1 before anything is changed, pass 2 through the pool), then step
//!   8: it creates the first WAL segment if the log was empty and runs a
//!   checkpoint, whose `CONTROL` slot clears the clean-shutdown flag and
//!   whose sequence number becomes this open's salt (TS-09). Only then do
//!   the threads start.
//! - **Create** writes the files of TS-05, `data-1` with the catalog tree
//!   holding the default schema and default graph owned by the principal it
//!   receives, the statistics tree and the default graph's trees (TS-17
//!   Creation), then opens the location as open does: its log is empty and
//!   its flag set.
//! - **Open** also loads the catalog (tokens, cache, statistics) before its
//!   checkpoint, adding to the statistics the `STATS_DELTA` records that
//!   recovery collected, with no recount (TS-13 step 7;
//!   [`crate::catalog::open`]).
//! - **Close** stops the checkpointer, runs the final checkpoint with the
//!   flag set, stops the writer, then releases `LOCK` (TS-11). An unusable
//!   database runs no checkpoint (TS-12).
//! - **Drop** without close stops the threads without a checkpoint; the
//!   flag stays clear, so the next open recovers (FR-DB-009).

use crate::sync::atomic::AtomicU64;
use crate::sync::thread::JoinHandle;
use crate::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::btree::{LogState, Store, Trees};
use super::checkpoint::{self, Checkpoints};
use super::control::{Control, ControlSlots};
use super::datafile::Datafile;
use super::error::{Error, Health, Result};
use super::freelist::FreeList;
use super::memory::{MemoryAccountant, Reservation};
use super::page::PAGE_SIZE;
use super::pool::{DEFAULT_FLOOR_PERMILLE, Pool, Sizing};
use super::recovery;
use super::spill::clear_tmp;
use super::spill::temp::{TempPlan, Tiers};
use super::wal::{
    ClosedGroup, FRAME_SIZE, OpenGroup, PAYLOAD, TEMP_SEGMENT, Wal, group_buffer_frames,
};
use super::{Storage, StorageLock};
use crate::catalog::{self, Catalog};
use crate::obs::MetricsSink;
use crate::tx::bulk_latch::{InstallGuard, LoadGuard};
use crate::tx::commit::{IdCounters, Ids};
use crate::tx::gc;
use crate::tx::mvcc::Mvcc;
use crate::tx::status::{Reason, Status};

/// The on-disk format version this crate reads and writes (TS-28). Open
/// refuses an older version with [`Error::MigrationRequired`] before it
/// writes anything.
///
/// Version 5 (rmp #556) is a superset of version 4: every record, key and
/// page of version 4 keeps its bytes and its meaning, so `migrate` changes
/// only the version in `CONTROL`. It adds:
///
/// - **record tags 19 to 27**, one per numeric type beside INT64 and
///   FLOAT64 (`RESERVED` in `src/types/record.rs`);
/// - **index keys of those types**: the key of a number may go on after its
///   first eight mantissa bytes ([`crate::types::key`]);
/// - **a third adjacency direction** ([`crate::storage::graph::UND`]), also
///   in degree keys and in the statistics of edges, and the **undirected
///   mark** of an edge record ([`crate::storage::graph::UNDIRECTED`]);
/// - **the second form of a graph type**, with a version byte 2
///   (`src/query/graph_type.rs`).
///
/// Version 4 names the database in the data file and in each WAL segment
/// (rmp #489). Version 3 (rmp #451) writes a duration as its four
/// components.
pub(crate) const FORMAT_VERSION: u32 = 5;

/// The oldest format version page 0 of the data file may name in a database
/// whose `CONTROL` names [`FORMAT_VERSION`]: a migration that changes no
/// page leaves the version the file was written with, and `CONTROL` alone
/// decides the version of the database (TS-28).
pub(crate) const DATA_VERSION_MIN: u32 = 4;

/// Name of the lock target (TS-27).
pub(crate) const LOCK: &str = "LOCK";
/// Name of the control file (TS-05).
pub(crate) const CONTROL: &str = "CONTROL";
/// Name `CONTROL` is written under before its rename (TS-05, TS-26 restore
/// step 5).
pub(crate) const CONTROL_TMP: &str = "CONTROL.tmp";
/// Name of the file a restore writes before `CONTROL` (TS-26 restore steps 4
/// and 6): the backup's `stop`, which recovery must reach. Every open of
/// the location enforces it until an open has recovered past `stop` and
/// written its checkpoint; that open removes the file. PostgreSQL keeps the
/// same requirement in `backup_label` and then in `pg_control`
/// (`backupEndRequired`, R-PG `src/backend/access/transam/xlogrecovery.c:546-560,
/// 931-964`), and refuses to start with "WAL ends before end of online
/// backup" (`src/backend/access/transam/xlog.c:6583-6599`).
pub(crate) const BACKUP_END: &str = "BACKUP_END";

/// The content of [`BACKUP_END`]: `stop`, then the CRC-32C of those 8
/// bytes, little-endian.
pub(crate) fn encode_backup_end(stop: u64) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[..8].copy_from_slice(&stop.to_le_bytes());
    let crc = crc32c::crc32c(&b[..8]);
    b[8..].copy_from_slice(&crc.to_le_bytes());
    b
}

/// The `stop` a [`BACKUP_END`] file holds, or `None` if it is damaged.
fn decode_backup_end(b: &[u8]) -> Option<u64> {
    let (stop, crc) = (b.get(..8)?, b.get(8..12)?);
    (b.len() == 12 && crc32c::crc32c(stop).to_le_bytes() == crc)
        .then(|| u64::from_le_bytes(stop.try_into().expect("8 bytes")))
}

/// Name of the data file of generation `g`.
pub(crate) fn data_name(g: u64) -> String {
    format!("data-{g}")
}

/// The value of `digits` if it is a `u64` in canonical decimal form: no
/// sign and no leading zero, so that it names exactly one generation.
fn decimal(digits: &str) -> Option<u64> {
    let v: u64 = digits.parse().ok()?;
    (v.to_string() == digits).then_some(v)
}

/// The generation of a data file name `data-<g>` (TS-05).
fn data_generation(name: &OsStr) -> Option<u64> {
    decimal(name.to_str()?.strip_prefix("data-")?)
}

/// The generation of a file of the file set: `data-<g>` (TS-05) or a WAL
/// segment `wal-<g>-<lsn>`, with `<lsn>` 16 lowercase hexadecimal digits
/// (TS-09). Any other name is not part of the file set.
pub(crate) fn file_set_generation(name: &OsStr) -> Option<u64> {
    if let Some(g) = data_generation(name) {
        return Some(g);
    }
    let (g, lsn) = name.to_str()?.strip_prefix("wal-")?.split_once('-')?;
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    if lsn.len() != 16 || !lsn.bytes().all(hex) {
        return None;
    }
    decimal(g)
}

/// Whether create or open removes `name` from a location whose live
/// generation is `live` (`None` for a location without `CONTROL`): a file
/// of the file set of any other generation, a segment or a `CONTROL` whose
/// creation a crash interrupted before its rename (TS-09, TS-05). Only
/// names the crate creates match; `LOCK` and [`BACKUP_END`] never do. Spill
/// files lie in `tmp/`, which create and open empty ([`clear_tmp`]).
fn is_leftover(name: &OsStr, live: Option<u64>) -> bool {
    file_set_generation(name).is_some_and(|g| Some(g) != live)
        || name == TEMP_SEGMENT
        || name == CONTROL_TMP
}

/// Checkpoint triggers (TS-11): every `interval` or every `commits`
/// commits, whichever comes first, or when the WAL written since the redo
/// point reaches `wal_bytes`; and the period of garbage collection (TS-14).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tuning {
    /// Time between periodic checkpoints.
    pub(crate) checkpoint_interval: Duration,
    /// Commits between checkpoints.
    pub(crate) checkpoint_commits: u64,
    /// WAL bytes since the redo point that start a checkpoint.
    pub(crate) checkpoint_wal_bytes: u64,
    /// Time between periodic garbage-collection passes; commits also wake
    /// the collector.
    pub(crate) gc_interval: Duration,
    /// Whether the buffer cleaner `lpg-cleaner` runs (TS-08 Cleaner).
    /// Without it, misses evict through the synchronous sweep alone, as
    /// PostgreSQL's backends do when `bgwriter_lru_maxpages = 0` turns its
    /// background writer's cleaning off (R-PG @ `71e406c`
    /// `src/backend/storage/buffer/bufmgr.c:3850-3855, 3915`). Tests that
    /// count every write turn it off.
    pub(crate) cleaner: bool,
}

impl Default for Tuning {
    /// Neo4j's `db.checkpoint.interval.time` and `db.checkpoint.interval.tx`
    /// defaults, 15 minutes and 100 000 transactions (TS-11); the WAL
    /// volume at which PostgreSQL's defaults request a checkpoint, 512 MiB
    /// ([`CHECKPOINT_WAL_BYTES`]); and Memgraph's garbage-collection period,
    /// 30 seconds (TS-14).
    fn default() -> Tuning {
        Tuning {
            checkpoint_interval: Duration::from_secs(15 * 60),
            checkpoint_commits: 100_000,
            checkpoint_wal_bytes: CHECKPOINT_WAL_BYTES,
            gc_interval: Duration::from_secs(30),
            cleaner: true,
        }
    }
}

/// The WAL volume trigger of TS-11, 512 MiB: the WAL written since the
/// redo point at which PostgreSQL's defaults request a checkpoint.
/// PostgreSQL derives `CheckPointSegments` = ⌊`max_wal_size` / (1 +
/// `checkpoint_completion_target`)⌋ segments (R-PG @ `71e406c`
/// `src/backend/access/transam/xlog.c:2255-2281`), ⌊64 / 1.9⌋ = 33 with its
/// defaults of 1 GB and 0.9 and 16 MiB segments
/// (`src/backend/utils/misc/postgresql.conf.sample:281, 284`), and requests
/// the checkpoint once the WAL reaches `CheckPointSegments − 1` segments
/// past the redo point's (`XLogCheckpointNeeded`, `xlog.c:2364-2372`): 32
/// segments of 16 MiB.
pub(crate) const CHECKPOINT_WAL_BYTES: u64 = 32 * (16 << 20);

/// What recovery did at open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RecoveryStats {
    /// Valid groups from the redo point to the WAL end.
    pub(crate) groups: u64,
    /// Page records redone (TS-13 step 6).
    pub(crate) pages: u64,
    /// WAL bytes from the redo point to the WAL end.
    pub(crate) bytes: u64,
    /// Whether the log was empty.
    pub(crate) empty_log: bool,
    /// Whether `CONTROL` recorded a clean shutdown.
    pub(crate) clean: bool,
    /// `STATS_DELTA` records of commits that open added to the statistics
    /// (TS-17).
    pub(crate) stats_records: u64,
}

/// The state of one open database, shared with its threads.
pub(crate) struct Core {
    /// The database location.
    pub(crate) location: PathBuf,
    /// The storage of the location.
    pub(crate) storage: Arc<dyn Storage>,
    pub(crate) health: Arc<Health>,
    pub(crate) durable_lsn: Arc<AtomicU64>,
    pub(crate) accountant: Arc<MemoryAccountant>,
    pub(crate) control: Mutex<ControlSlots>,
    pub(crate) pool: Pool,
    pub(crate) data: Arc<Datafile>,
    pub(crate) trees: Trees,
    pub(crate) wal: Wal,
    pub(crate) checkpoints: Checkpoints,
    /// The MVCC state (TS-14); empty at open (TS-13 step 7).
    pub(crate) mvcc: Mvcc,
    /// The identifier counters (TS-07), from the recovered high-water
    /// marks.
    pub(crate) ids: IdCounters,
    /// The catalog state: tokens, cache, statistics (TS-17).
    pub(crate) catalog: Catalog,
    pub(crate) sink: Arc<dyn MetricsSink>,
    pub(crate) recovered: RecoveryStats,
    /// Spill files created in this open: the `<n>` of the next one's name
    /// `<kind>-<n>` (TS-05 Spill files).
    /// Shared with the operators' [`super::spill::SpillDir`]s, which may
    /// outlive the open.
    pub(crate) spill_names: Arc<AtomicU64>,
    /// The temporary locations of this open, fastest first (TS-05
    /// Locations; rmp #251).
    pub(crate) temp: Arc<Tiers>,
    /// The compiled statements of this open (TS-20 Plan cache; rmp #220).
    pub(crate) plans: Arc<crate::query::cache::PlanCache<crate::query::exec::Compiled>>,
    /// Tests only: replaces the quota of every operator workspace (Q_op,
    /// TS-20 Memory), so that any input spills.
    #[cfg(test)]
    pub(crate) spill_quota_override: crate::sync::Mutex<Option<u64>>,
    /// Tests only: while set, algorithm runs take no memory from the free
    /// part of the cap (`algo::mem::FreeShare`): their arrays go to their
    /// files, their sorts spill at Q_op and their caches stop at their
    /// budgets, as when the cap has nothing free. A set
    /// `spill_quota_override` has the same effect.
    #[cfg(test)]
    pub(crate) free_off: crate::sync::atomic::AtomicBool,
    /// Whether the statements of this engine wrap each operator in an
    /// `AssertingOperator` (tests, rmp #102; `query::exec::asserting`).
    /// On by default, so that every test checks the operator contract;
    /// the test framework's environment turns it off rarely.
    #[cfg(test)]
    pub(crate) asserting_ops: crate::sync::atomic::AtomicBool,
    /// Tests only: how often a fast load found the Load latch held and
    /// waited for it ([`Engine::backup_or_load`]).
    #[cfg(test)]
    pub(crate) load_waits: AtomicU64,
    /// Tests only: how often a step of a bulk build found the Install latch
    /// held by a backup, and waited for it or left its work to the backup
    /// ([`Engine::install_step`], [`Engine::release_step`]).
    #[cfg(test)]
    pub(crate) install_waits: AtomicU64,
    /// Tests only: skip TS-16 step 2, so that the apply meets an overrun.
    #[cfg(test)]
    pub(crate) skip_reserve: crate::sync::atomic::AtomicBool,
    /// Tests only: exact statistics recounts run
    /// ([`crate::storage::graph::recount`]).
    #[cfg(test)]
    pub(crate) recounts: AtomicU64,
    /// Tests only: adjacency and degree entries the statistics of label
    /// changes read ([`crate::storage::graph::stats_delta`]).
    #[cfg(test)]
    pub(crate) label_change_reads: AtomicU64,
    /// Tests only: lock escalations (TS-15 Escalation).
    #[cfg(test)]
    pub(crate) escalations: AtomicU64,
    /// Tests only: commits whose pre-latch derivation was computed again
    /// under the latch (TS-16 Pre-latch phase).
    #[cfg(test)]
    pub(crate) rederived: AtomicU64,
    /// Tests only: buffer pool misses of the committing thread while it
    /// held the commit latch, in the last transaction commit.
    #[cfg(test)]
    pub(crate) latched_misses: AtomicU64,
    /// Tests only: commits on the large path (TS-16 Large path).
    #[cfg(test)]
    pub(crate) large_commits: AtomicU64,
    /// Tests only: internal batches of a large commit's apply tried again
    /// after a memory refusal (rmp #135).
    #[cfg(test)]
    pub(crate) large_retries: AtomicU64,
    /// Tests only: internal batches of the last large commit's apply, or of
    /// its re-apply at open.
    #[cfg(test)]
    pub(crate) large_batches: AtomicU64,
    /// Tests only: the last large commit's reserve: height bound, copy
    /// pages, frame pages, and the bytes free under the cap before it
    /// (rmp #135).
    #[cfg(test)]
    pub(crate) last_reserve: crate::sync::Mutex<Option<(u64, u64, u64, u64)>>,
    /// Tests only: a small-path commit refused memory fails instead of
    /// being retried on the large path, so a test sees its undo.
    #[cfg(test)]
    pub(crate) no_large_retry: crate::sync::atomic::AtomicBool,
    /// Tests only: skip the validation of pre-latch reads (ablation).
    #[cfg(test)]
    pub(crate) skip_prelatch_validation: crate::sync::atomic::AtomicBool,
    /// Tests only: run once between a commit's pre-latch phase and its
    /// latch.
    #[cfg(test)]
    pub(crate) prelatch_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: the point at which a large commit fails as a crash
    /// would stop it ([`crate::tx::commit::LargeCrash`]).
    #[cfg(test)]
    pub(crate) large_crash: Mutex<Option<crate::tx::commit::LargeCrash>>,
    /// The online index builds of this open (TS-18).
    pub(crate) builds: crate::index::Builds,
    /// The accountant's bytes for the two WAL group buffers (TS-08).
    _wal_buffers: Reservation,
    /// Declared last, so it is released after every file is closed.
    _lock: Box<dyn StorageLock>,
}

impl Core {
    /// The trees of the database.
    pub(crate) fn store(&self) -> Store<'_> {
        Store {
            pool: &self.pool,
            data: &self.data,
            trees: &self.trees,
            health: &self.health,
            status: None,
        }
    }

    /// The `CONTROL` file, locked.
    pub(crate) fn control(&self) -> MutexGuard<'_, ControlSlots> {
        // A `CONTROL` write either completes or sets the unusable latch.
        self.control.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Closes the open group for the writer, under the commit latch, if a
    /// member, a commit or an internal batch, has joined it (TS-09
    /// Members).
    ///
    /// Once the database is unusable it closes nothing (TS-12): the writer
    /// then fails the waiting commits. Checked under the latch, after any
    /// batch that held it has undone itself or joined.
    fn close_group(&self, spare: Vec<u8>) -> Option<ClosedGroup> {
        let mut st = self.store().lock();
        if self.health.is_unusable() {
            return None;
        }
        let log = st.log();
        log.group.has_members().then(|| log.group.close(spare))
    }
}

impl Drop for Core {
    /// Files of a stream held past `close` give their names back before
    /// `LOCK` is released, which another open may then use
    /// ([`Tiers::retire`]).
    fn drop(&mut self) {
        if Arc::strong_count(&self.temp) > 1 {
            self.temp.retire();
        }
    }
}

/// One open database: its core and its threads.
pub(crate) struct Engine {
    core: Arc<Core>,
    threads: Vec<JoinHandle<()>>,
    /// Whether this handle owns the database: its drop stops the threads.
    /// An index build thread works through a handle that does not
    /// ([`Engine::handle`]).
    owner: bool,
    /// The status of the request this handle works for
    /// ([`Engine::with_status`]).
    status: Option<Arc<Status>>,
}

/// Takes `LOCK` (TS-27). A missing `LOCK` is [`Error::LockMissing`] and is
/// never recreated: another handle may still hold the lock on the deleted
/// file, and a new file would let a second handle open the database
/// (FR-DB-006, FR-DB-007).
fn take_lock(storage: &dyn Storage, path: &Path) -> Result<Box<dyn StorageLock>> {
    storage.try_lock(path).map_err(|e| match e.kind() {
        io::ErrorKind::WouldBlock => Error::Locked,
        io::ErrorKind::NotFound => Error::LockMissing,
        _ => Error::Io(e),
    })
}

/// Whether the location holds `CONTROL`, that is a database (TS-05).
fn has_control(storage: &dyn Storage, location: &Path) -> Result<bool> {
    Ok(storage.list(location)?.iter().any(|n| n == CONTROL))
}

/// Runs the body `f` of the background thread `name`. A panic of it does
/// not end the thread unnoticed (TS-02 Background threads): it sets the
/// unusable latch, so later operations fail instead of running without the
/// thread, and is reported as a `tracing` event of target
/// `lpg::background`.
///
/// Unwind safety: what the body shares with other threads is used by them
/// only while the latch is clear.
///
/// # Errors
///
/// [`Error::Unusable`] if `f` panicked.
pub(crate) fn guard_thread<T>(
    health: &super::error::Health,
    name: &'static str,
    f: impl FnOnce() -> T,
) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|p| {
        let e = health.fail(Error::Unusable);
        report_panic(name, &*p, true);
        e
    })
}

/// Reports the panic `p`, caught on the background thread `thread`, as a
/// `tracing` event of target `lpg::background`. `unusable`: whether it made
/// the database unusable.
pub(crate) fn report_panic(thread: &str, p: &(dyn std::any::Any + Send), unusable: bool) {
    let message = p
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| p.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message");
    tracing::error!(
        target: "lpg::background",
        thread = thread,
        panic = message,
        unusable = unusable,
        "a background thread panicked"
    );
}

impl Engine {
    /// Creates a database at `location`, an existing directory, and opens
    /// it (TS-05). `memory_cap` bounds the memory the database accounts for
    /// (FR-LIM-003). `owner` is the principal recorded as the owner of the
    /// default schema and default graph; it is required and has no default
    /// (FR-DB-005, FR-AUTH-002). No authorisation request is made.
    ///
    /// Order: fail if `CONTROL` exists; create and lock `LOCK`; fail if
    /// `CONTROL` exists now; remove every file of the file set, `wal-temp`,
    /// `CONTROL.tmp`, [`BACKUP_END`] and sort run files left by an
    /// interrupted create or restore, never other files; create
    /// `data-1` with its header page and first extent, synced; `sync_dir`;
    /// write `CONTROL` last, as `CONTROL.tmp`, synced, renamed to `CONTROL`;
    /// `sync_dir`. A location is a database exactly when `CONTROL` exists,
    /// and it exists only whole, so a failure or a crash before the rename
    /// leaves no database, and a later create overwrites what it left.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] if `memory_cap` is too small for the
    /// buffer pool, or `owner` is empty or longer than 1 024 bytes, both with
    /// nothing changed; [`Error::DatabaseExists`] if `CONTROL` exists, with
    /// nothing changed (FR-DB-003); [`Error::Locked`] if another handle holds
    /// `LOCK`; [`Error::LockMissing`] if `LOCK` is deleted between its
    /// creation and the lock; [`Error::Io`].
    pub(crate) fn create(
        location: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        owner: &str,
        sink: Arc<dyn MetricsSink>,
    ) -> Result<Engine> {
        Engine::create_tuned(
            location,
            storage,
            memory_cap,
            owner,
            sink,
            Tuning::default(),
        )
    }

    /// [`Engine::create`] with the checkpoint triggers `tuning`.
    ///
    /// # Errors
    ///
    /// As [`Engine::create`].
    pub(crate) fn create_tuned(
        location: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        owner: &str,
        sink: Arc<dyn MetricsSink>,
        tuning: Tuning,
    ) -> Result<Engine> {
        Engine::create_with(
            location,
            storage,
            memory_cap,
            owner,
            sink,
            tuning,
            &TempPlan::default(),
        )
    }

    /// [`Engine::create_tuned`] with the temporary locations of `temp`
    /// (TS-05 Locations).
    ///
    /// # Errors
    ///
    /// As [`Engine::create`]; [`Error::Io`] when a directory of the
    /// application's list cannot hold a private folder.
    pub(crate) fn create_with(
        location: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        owner: &str,
        sink: Arc<dyn MetricsSink>,
        tuning: Tuning,
        temp: &TempPlan,
    ) -> Result<Engine> {
        Sizing::new(memory_cap, DEFAULT_FLOOR_PERMILLE)?;
        let trees = catalog::bootstrap(owner)?;
        let s = &*storage;
        if has_control(s, location)? {
            return Err(Error::DatabaseExists);
        }
        let lock_path = location.join(LOCK);
        match s.create(&lock_path) {
            Ok(_) => {}
            // Left by an interrupted create.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let lock = take_lock(s, &lock_path)?;
        // Another creator may have finished between the check and the lock.
        if has_control(s, location)? {
            return Err(Error::DatabaseExists);
        }
        for name in s.list(location)? {
            // Without `CONTROL` the location holds no database (TS-05), so
            // every file of the file set and every leftover the crate
            // names is stale, as is the backup end of a restore that never
            // wrote `CONTROL`: none of them applies to the new database. A
            // WAL segment of another database would otherwise be replayed
            // from the new redo point 0. As PostgreSQL removes its leftover
            // temporary files at startup (R-PG
            // `src/backend/storage/file/fd.c:3321`), only names the crate
            // creates are removed.
            if is_leftover(&name, None) || name == BACKUP_END {
                s.remove(&location.join(name))?;
            }
        }
        // The spill folder, emptied so that no stale file collides with a
        // spill file name (TS-05 Leftovers); never synced.
        clear_tmp(s, location)?;
        let tiers = Tiers::build(temp, &storage, location)?;
        let health = Arc::new(Health::default());
        let uuid = new_uuid();
        let data = Datafile::create(
            s,
            &location.join(data_name(1)),
            FORMAT_VERSION,
            uuid,
            health.clone(),
            sink.clone(),
            &catalog::bootstrap_trees(&trees),
        )?;
        // The names of LOCK and data-1 are durable before CONTROL exists.
        s.sync_dir(location)?;
        let control = Control {
            format_version: FORMAT_VERSION,
            page_size: PAGE_SIZE as u32,
            uuid,
            generation: 1,
            clean_shutdown: true,
            redo_point: 0,
            commit_ts: 0,
            next_element_id: catalog::created_ids().next_element_id,
            next_catalog_id: catalog::created_ids().next_catalog_id,
            next_token_id: catalog::created_ids().next_token_id,
        };
        let control = ControlSlots::create(s, location, control, health.clone())?;
        let rec = recovery::scan(s, location, 1, control.current())?;
        Engine::start(
            location, storage, memory_cap, sink, health, control, data, rec, lock, tuning, 0, tiers,
        )
    }

    /// Opens the database at `location` (TS-13, TS-28). `memory_cap`
    /// bounds the memory the database accounts for (FR-LIM-003).
    ///
    /// Steps: fail if `CONTROL` is absent, creating nothing; take `LOCK`,
    /// failing if it is absent and creating nothing, since recreating it
    /// would let a second handle open the database while the first still
    /// holds the lock on the deleted file; read both `CONTROL` slots and check
    /// the format version; check that `data-<g>` and the WAL segments name
    /// the database of `CONTROL`, and find the end of the WAL
    /// ([`super::recovery`]); remove the data files and WAL segments of every
    /// other generation, a leftover temporary segment and a leftover
    /// `CONTROL.tmp`; create `tmp/` if missing and remove every spill file
    /// in it ([`super::spill`]); recover from the WAL, which
    /// must reach the `stop` of a [`BACKUP_END`] left by a restore; read
    /// page 0 of `data-<g>` and check it holds the same version; run the
    /// open checkpoint (TS-13 step 8) and start the threads; then remove
    /// [`BACKUP_END`]. A missing `data-<g>` is corruption and is never
    /// recreated.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] if `memory_cap` is too small for the
    /// buffer pool; [`Error::NoDatabase`] (FR-DB-004); [`Error::Locked`]
    /// (FR-DB-006, FR-DB-007); [`Error::LockMissing`] if `CONTROL` exists
    /// and `LOCK` does not, with no file created (TS-27);
    /// [`Error::Corruption`] if both `CONTROL` slots
    /// are invalid, `data-<g>` is missing or of another database, page 0
    /// fails its checksum, the versions differ (FR-REC-003), a WAL segment is
    /// of another database, a WAL segment is missing or the WAL is
    /// corrupt (FR-REC-008), or the WAL ends before the `stop` of a
    /// [`BACKUP_END`] or that file is damaged (TS-26 restore step 6);
    /// [`Error::MigrationRequired`] for an older format and
    /// [`Error::NewerFormat`] for a newer one, both before anything is
    /// written (TS-28); [`Error::Io`].
    pub(crate) fn open(
        location: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        sink: Arc<dyn MetricsSink>,
    ) -> Result<Engine> {
        Engine::open_tuned(location, storage, memory_cap, sink, Tuning::default())
    }

    /// [`Engine::open`] with the checkpoint triggers `tuning`.
    ///
    /// # Errors
    ///
    /// As [`Engine::open`].
    pub(crate) fn open_tuned(
        location: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        sink: Arc<dyn MetricsSink>,
        tuning: Tuning,
    ) -> Result<Engine> {
        Engine::open_with(
            location,
            storage,
            memory_cap,
            sink,
            tuning,
            &TempPlan::default(),
        )
    }

    /// [`Engine::open_tuned`] with the temporary locations of `temp`
    /// (TS-05 Locations).
    ///
    /// # Errors
    ///
    /// As [`Engine::open`]; [`Error::Io`] when a directory of the
    /// application's list cannot hold a private folder.
    pub(crate) fn open_with(
        location: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        sink: Arc<dyn MetricsSink>,
        tuning: Tuning,
        temp: &TempPlan,
    ) -> Result<Engine> {
        Sizing::new(memory_cap, DEFAULT_FLOOR_PERMILLE)?;
        let s = &*storage;
        // Step 1.
        let control_file = match s.open(&location.join(CONTROL)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Error::NoDatabase),
            Err(e) => return Err(e.into()),
        };
        // Step 2.
        let lock = take_lock(s, &location.join(LOCK))?;
        // Step 3.
        let health = Arc::new(Health::default());
        let control = ControlSlots::open(control_file, health.clone(), &*sink)?;
        let c = *control.current();
        if c.format_version < FORMAT_VERSION {
            return Err(Error::MigrationRequired {
                found: c.format_version,
                required: FORMAT_VERSION,
            });
        }
        if c.format_version > FORMAT_VERSION {
            return Err(Error::NewerFormat {
                found: c.format_version,
                supported: FORMAT_VERSION,
            });
        }
        if c.page_size as usize != PAGE_SIZE {
            return Err(Error::Corruption(format!(
                "CONTROL page size {} differs from {PAGE_SIZE}",
                c.page_size
            )));
        }
        let data_path = location.join(data_name(c.generation));
        let data_file = s.open(&data_path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => {
                Error::Corruption(format!("{} is missing", data_path.display()))
            }
            _ => Error::Io(e),
        })?;
        let data = Datafile::attach(data_file, health.clone(), sink.clone())?;
        // The files must be of one database before anything is replayed,
        // written or removed (rmp #489).
        data.check_database(&c.uuid)?;
        // Step 4 and pass 1.
        let rec = recovery::scan(s, location, c.generation, &c)?;
        let mut removed = false;
        let mut min_wal_end = 0;
        let mut backup_end = false;
        for name in s.list(location)? {
            if name == BACKUP_END {
                let f = s.open(&location.join(BACKUP_END))?;
                let mut b = [0u8; 13];
                let n = f.read_at(&mut b, 0)?;
                min_wal_end = decode_backup_end(&b[..n])
                    .ok_or_else(|| Error::Corruption(format!("{BACKUP_END} fails its checksum")))?;
                backup_end = true;
                continue;
            }
            // Files of other generations (TS-05); a segment or a `CONTROL`
            // whose creation a crash interrupted before its rename (TS-09,
            // TS-05).
            if is_leftover(&name, Some(c.generation)) {
                s.remove(&location.join(name))?;
                removed = true;
            }
        }
        if removed {
            s.sync_dir(location)?;
        }
        // The spill files a crash left, as PostgreSQL removes temporary
        // files at startup (R-PG `src/backend/postmaster/postmaster.c:1332`,
        // `RemovePgTempFiles`); before `start`, whose index builds may
        // spill.
        clear_tmp(s, location)?;
        // And those it left in the other temporary locations.
        let tiers = Tiers::build(temp, &storage, location)?;
        let engine = Engine::start(
            location,
            storage.clone(),
            memory_cap,
            sink,
            health,
            control,
            data,
            rec,
            lock,
            tuning,
            min_wal_end,
            tiers,
        )?;
        if backup_end {
            // Recovery reached `stop` and the open checkpoint recorded a
            // redo point at or past it, so later opens no longer need it.
            storage.remove(&location.join(BACKUP_END))?;
            storage.sync_dir(location)?;
        }
        Ok(engine)
    }

    /// TS-13 steps 6–8 on a location whose `LOCK` is held, whose `CONTROL`
    /// was read and whose WAL was scanned (`rec`), then the threads. The WAL
    /// must reach `min_wal_end` (TS-26 restore step 6).
    #[expect(
        clippy::too_many_arguments,
        reason = "the parts create and open have prepared"
    )]
    fn start(
        location: &Path,
        storage: Arc<dyn Storage>,
        memory_cap: u64,
        sink: Arc<dyn MetricsSink>,
        health: Arc<Health>,
        control: ControlSlots,
        data: Datafile,
        rec: recovery::Scanned,
        lock: Box<dyn StorageLock>,
        tuning: Tuning,
        min_wal_end: u64,
        temp: Arc<Tiers>,
    ) -> Result<Engine> {
        let c = *control.current();
        if rec.wal_end < min_wal_end {
            // PostgreSQL: "WAL ends before end of online backup" (R-PG
            // `src/backend/access/transam/xlog.c:6598`).
            return Err(Error::Corruption(format!(
                "the WAL ends at {:#x}, before the end of the backup at {min_wal_end:#x}",
                rec.wal_end
            )));
        }
        let data = Arc::new(data);
        let accountant = MemoryAccountant::with_sink(memory_cap, sink.clone());
        // Every record up to the WAL end is durable.
        let durable_lsn = Arc::new(AtomicU64::new(rec.wal_end));
        let pool = Pool::new(
            data.clone(),
            accountant.clone(),
            health.clone(),
            durable_lsn.clone(),
            sink.clone(),
            DEFAULT_FLOOR_PERMILLE,
        )?;
        // Pass 2, through the pool. Its pages reach the data file before
        // page 0 is read; the open checkpoint syncs them.
        let mut replay = catalog::stats::Replay::default();
        let mut large = None;
        let redone = recovery::redo(&rec, &pool, &data, &c.uuid, &mut replay, &mut large)?;
        if redone > 0 {
            pool.write_dirty()?;
        }
        let header = data.load_header()?;
        if !(DATA_VERSION_MIN..=c.format_version).contains(&header.format_version) {
            return Err(Error::Corruption(format!(
                "data file format version {} does not belong to CONTROL version {}",
                header.format_version, c.format_version
            )));
        }
        // The open group's buffer and the writer's, reserved once for the
        // life of the open (TS-08, TS-09 Open-group buffer).
        let frames = group_buffer_frames(memory_cap);
        let wal_buffers = pool.reserve(2 * (frames * FRAME_SIZE + PAYLOAD) as u64)?;
        let (free, last_batch) = FreeList::load(&pool, &header)?;
        let log = LogState {
            group: OpenGroup::new(
                1,
                rec.wal_end,
                Vec::with_capacity(frames * FRAME_SIZE),
                frames,
                rec.counters,
            ),
            counters: rec.counters,
            horizon: rec.redo_point,
        };
        let trees = Trees::new(&header, free, last_batch, log);
        let recovered = RecoveryStats {
            groups: rec.groups,
            pages: redone,
            bytes: rec.bytes,
            empty_log: rec.empty_log,
            clean: c.clean_shutdown,
            stats_records: replay.records(),
        };
        let wal = Wal::new(
            location,
            storage.clone(),
            c.generation,
            c.uuid,
            rec.segments,
            durable_lsn.clone(),
            rec.counters,
            health.clone(),
            sink.clone(),
        );
        let plans = Arc::new(crate::query::cache::PlanCache::default());
        let core = Arc::new(Core {
            location: location.to_path_buf(),
            storage,
            health,
            durable_lsn,
            accountant,
            control: Mutex::new(control),
            pool,
            data,
            trees,
            wal,
            checkpoints: Checkpoints::new(c.redo_point, tuning),
            // TS-13 step 7: the old-version store starts empty.
            mvcc: Mvcc::default(),
            ids: IdCounters::new(Ids {
                next_element_id: rec.counters.next_element_id,
                next_catalog_id: rec.counters.next_catalog_id,
                next_token_id: rec.counters.next_token_id,
            }),
            catalog: Catalog::default(),
            sink,
            recovered,
            spill_names: Arc::new(AtomicU64::new(0)),
            temp,
            plans: plans.clone(),
            #[cfg(test)]
            spill_quota_override: crate::sync::Mutex::new(None),
            #[cfg(test)]
            free_off: crate::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            asserting_ops: crate::sync::atomic::AtomicBool::new(true),
            #[cfg(test)]
            load_waits: AtomicU64::new(0),
            #[cfg(test)]
            install_waits: AtomicU64::new(0),
            #[cfg(test)]
            skip_reserve: crate::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            recounts: AtomicU64::new(0),
            #[cfg(test)]
            label_change_reads: AtomicU64::new(0),
            #[cfg(test)]
            escalations: AtomicU64::new(0),
            #[cfg(test)]
            rederived: AtomicU64::new(0),
            #[cfg(test)]
            latched_misses: AtomicU64::new(0),
            #[cfg(test)]
            large_commits: AtomicU64::new(0),
            #[cfg(test)]
            large_retries: AtomicU64::new(0),
            #[cfg(test)]
            large_batches: AtomicU64::new(0),
            #[cfg(test)]
            last_reserve: crate::sync::Mutex::new(None),
            #[cfg(test)]
            no_large_retry: crate::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            skip_prelatch_validation: crate::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            prelatch_hook: Mutex::new(None),
            #[cfg(test)]
            large_crash: Mutex::new(None),
            builds: crate::index::Builds::default(),
            _wal_buffers: wal_buffers,
            _lock: lock,
        });
        // Cached plans give their memory back before a reservation fails
        // (TS-20 Plan cache).
        core.pool.set_reclaim(Box::new(move || plans.evict_one()));
        // The garbage tree, which every batch that sets a delete stamp
        // writes (TS-14 Garbage tree).
        let garbage = core.store().tree(catalog::GARBAGE_TREE)?.ok_or_else(|| {
            core.health
                .fail(Error::Corruption("the garbage tree is missing".into()))
        })?;
        core.trees.set_garbage(garbage.root());
        // A large commit whose apply a crash interrupted is applied again
        // from its logical records, before the catalog is read (TS-16 Large
        // path, re-apply).
        if let Some(l) = large {
            // Its groups need this open's salt: a crash before the open
            // checkpoint must leave them part of the log (rmp #378).
            checkpoint::claim_salt(&core)?;
            crate::tx::commit::reapply(&core, l)?;
        }
        // Step 7: the catalog and the statistics.
        catalog::open(&core, replay, c.commit_ts)?;
        // Step 8.
        if rec.empty_log {
            core.wal.create_first(rec.wal_end)?;
        }
        // Build records a crash left (`storage::btree::bulk`), read before
        // the open checkpoint publishes what open read.
        let leftover = core.store().build_records()?;
        checkpoint::run_open(&core)?;
        core.wal.set_salt(core.control().sequence());
        let mut engine = Engine {
            core,
            threads: Vec::with_capacity(4),
            owner: true,
            status: None,
        };
        let core = engine.core.clone();
        engine.spawn("lpg-wal", move || {
            core.wal.run_writer(
                |spare| core.close_group(spare),
                || core.checkpoints.request_precreate(),
                |end| core.checkpoints.note_wal(end),
                Vec::with_capacity(frames * FRAME_SIZE),
            );
        })?;
        let core = engine.core.clone();
        engine.spawn("lpg-checkpoint", move || checkpoint::run_thread(&core))?;
        let core = engine.core.clone();
        let first = !c.clean_shutdown;
        engine.spawn("lpg-gc", move || {
            gc::run_thread(&core, tuning.gc_interval, first);
        })?;
        if tuning.cleaner {
            let core = engine.core.clone();
            engine.spawn("lpg-cleaner", move || core.pool.run_cleaner())?;
        }
        // The pages of builds a crash interrupted, still owned by their
        // records, are released (`storage::btree::bulk`). ENOSPC or the
        // memory cap leaves a record in place, for a later release; the
        // database is consistent and stays usable (FR-REC-007).
        for (owner, _) in leftover {
            match engine.release_build(owner) {
                Err(e) if !(e.is_no_space() || matches!(e, Error::MemoryLimit { .. })) => {
                    return Err(e);
                }
                _ => {}
            }
        }
        // TS-18 step 7: every POPULATING index is built again.
        crate::index::restart_builds(&engine)?;
        Ok(engine)
    }

    /// A handle of the open database for a thread of its own (an index
    /// build, TS-18): it reads and commits like the owner's handle, and
    /// its drop stops nothing.
    pub(crate) fn handle(core: Arc<Core>) -> Engine {
        Engine {
            core,
            threads: Vec::new(),
            owner: false,
            status: None,
        }
    }

    /// This handle for the work of the request whose status is `status`:
    /// the transactions begun through it, their lock waits and commits, and
    /// the bulk operations that use it, end once the status is stopped
    /// ([`crate::tx::status`]).
    pub(crate) fn with_status(mut self, status: Arc<Status>) -> Engine {
        self.status = Some(status);
        self
    }

    /// A handle as [`Engine::handle`] with this handle's status.
    pub(crate) fn share(&self) -> Engine {
        let mut e = Engine::handle(self.core.clone());
        e.status.clone_from(&self.status);
        e
    }

    /// The status of the request this handle works for, if any.
    pub(crate) fn status(&self) -> Option<&Arc<Status>> {
        self.status.as_ref()
    }

    /// Why this handle's request was stopped, if it was: what ends its
    /// waits.
    fn stop_reason(&self) -> Option<Reason> {
        self.status.as_ref().and_then(|s| s.reason())
    }

    /// The Load latch ([`crate::tx::bulk_latch`]) for a fast initial load:
    /// waits while a backup holds it (TS-26 "a load requested while a backup
    /// runs waits"), until the handle's request is stopped. Counts a wait in
    /// tests.
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`].
    pub(crate) fn backup_or_load(&self) -> Result<LoadGuard<'_>> {
        let latches = &self.core.mvcc.locks.bulk;
        if let Some(g) = latches.try_load() {
            return Ok(g);
        }
        #[cfg(test)]
        self.core
            .load_waits
            .fetch_add(1, crate::sync::atomic::Ordering::SeqCst);
        latches.load(|| self.stop_reason())
    }

    /// The Install latch ([`crate::tx::bulk_latch`]) for one install step of
    /// a bulk build: waits while a backup holds it, until the handle's
    /// request is stopped. Counts a wait in tests.
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`].
    pub(crate) fn install_step(&self) -> Result<InstallGuard<'_>> {
        let latches = &self.core.mvcc.locks.bulk;
        if let Some(g) = latches.try_step() {
            return Ok(g);
        }
        #[cfg(test)]
        self.core
            .install_waits
            .fetch_add(1, crate::sync::atomic::Ordering::SeqCst);
        latches.step(|| self.stop_reason())
    }

    /// The Install latch for one release step of the build of tree `owner`.
    /// While a backup runs, a request, which may have been stopped, does not
    /// wait: `None`, and the backup releases the build. A handle of no
    /// request waits, as an index build's thread, which may use the tree
    /// identifier again.
    pub(crate) fn release_step(&self, owner: u64) -> Option<InstallGuard<'_>> {
        let latches = &self.core.mvcc.locks.bulk;
        if let Some(g) = latches.try_step() {
            return Some(g);
        }
        #[cfg(test)]
        self.core
            .install_waits
            .fetch_add(1, crate::sync::atomic::Ordering::SeqCst);
        if self.status.is_some() {
            latches.step_or_defer(owner)
        } else {
            latches.step(|| None).ok()
        }
    }

    /// Fails once the status of this handle's request is stopped.
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`].
    pub(crate) fn check_stopped(&self) -> Result<()> {
        match self.stop_reason() {
            Some(r) => Err(Error::Stopped(r)),
            None => Ok(()),
        }
    }

    /// Starts a commit of this handle's request: from now on a stop has no
    /// effect.
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`] if a stop came first.
    pub(crate) fn begin_commit(&self) -> Result<()> {
        match &self.status {
            Some(s) => s.begin_commit().map_err(Error::Stopped),
            None => Ok(()),
        }
    }

    /// The shared state, for a thread of its own ([`Engine::handle`]).
    pub(crate) fn core_arc(&self) -> Arc<Core> {
        self.core.clone()
    }

    fn spawn(&mut self, name: &'static str, f: impl FnOnce() + Send + 'static) -> Result<()> {
        let core = self.core.clone();
        let handle = crate::sync::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                // The error is latched and reported there.
                let _ = guard_thread(&core.health, name, f);
            })?;
        self.threads.push(handle);
        Ok(())
    }

    /// Stops the garbage collector, the checkpointer and the cleaner and
    /// waits for them, then stops the WAL writer and waits for it. The
    /// writer first makes every joined group durable.
    ///
    /// The writer stops last, as in [`Engine::close`]: a checkpoint in
    /// progress may wait for a group to become durable (TS-11 step 3), and
    /// the collector's last internal batch may join one after the stop is
    /// asked. Stopping the writer with the others let it exit before such a
    /// group joined; the checkpointer then waited for it for ever, and so
    /// did the drop that joined it (rmp #88: a drop after 2.45 million
    /// deletes hung in `Wal::wait_lsn`, `perf` on the stuck process).
    fn stop_threads(&mut self) {
        self.core.builds.stop();
        self.core.mvcc.stop_gc();
        self.core.checkpoints.stop();
        self.core.pool.stop_cleaner();
        #[cfg(test)]
        super::wal::TestPoints::run(&self.core.wal.points.stops_requested);
        // The writer is the first thread started (`Engine::start`).
        while self.threads.len() > 1 {
            // A panicked thread has nothing left to stop.
            let _ = self.threads.pop().expect("thread handle").join();
        }
        self.core.wal.stop();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }

    /// Stops the garbage collector, the checkpointer and the cleaner only
    /// (clean close, before the last garbage-collection pass and the final
    /// checkpoint, which writes every dirty frame itself).
    fn stop_checkpointer(&mut self) {
        // A stopped build leaves its index POPULATING: the next open builds
        // it again (TS-18 step 7).
        self.core.builds.stop();
        self.core.mvcc.stop_gc();
        self.core.checkpoints.stop();
        self.core.pool.stop_cleaner();
        while self.threads.len() > 1 {
            let _ = self.threads.pop().expect("thread handle").join();
        }
    }

    /// Closes the database cleanly (TS-11): stops the checkpointer, runs
    /// the last garbage-collection pass and the final checkpoint, whose
    /// `CONTROL` slot records a clean shutdown, stops the WAL writer and
    /// releases `LOCK`. No commit can be running: `close` takes the engine
    /// by value.
    ///
    /// The garbage the last pass leaves is in the garbage tree (TS-14), so
    /// the clean-shutdown flag does not depend on it: a last pass that
    /// fails with the database usable (ENOSPC or [`Error::MemoryLimit`],
    /// undone) leaves its garbage entries for the next open's passes, and
    /// the close completes with the flag set. Shutdown does not depend on
    /// garbage collection in Memgraph (its storage destructor stops the
    /// collector without a last pass, R-MG @ `847e224`
    /// `src/storage/v2/inmemory/storage.cpp:545-563`) or PostgreSQL (the
    /// shutdown checkpoint runs no vacuum, R-PG @ `1f22453`
    /// `src/backend/access/transam/xlog.c:7381-7420`).
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`] if the database is unusable: then no checkpoint
    /// runs and the flag stays clear, so the next open recovers (TS-11);
    /// errors of the checkpoint, and of the wait for the last pass's WAL
    /// group. `LOCK` is released in every case.
    pub(crate) fn close(mut self) -> Result<()> {
        self.stop_checkpointer();
        self.core.health.check()?;
        let mut clean = true;
        // The builds have stopped: pages a failed release left in a build
        // record are released now. If that fails too, the shutdown is not
        // clean, so the next open releases them, and migration, which needs
        // a clean shutdown, never reads their unwritten pages
        // (`storage::btree::bulk`).
        match self.release_builds() {
            Ok(()) => {}
            Err(_) if !self.core.health.is_unusable() => clean = false,
            Err(e) => return Err(e),
        }
        // No transaction is left, so the last pass removes every entry of
        // the garbage tree; its groups are made durable before the final
        // checkpoint (TS-14; `tx::gc`).
        match gc::pass(&self.core) {
            Ok(p) => {
                if let Some(seq) = p.group {
                    self.core.wal.wait_durable(seq)?;
                }
            }
            Err(_) if !self.core.health.is_unusable() => {}
            Err(e) => return Err(e),
        }
        checkpoint::run(&self.core, clean)?;
        self.stop_threads();
        Ok(())
    }

    /// Runs a checkpoint now (TS-11 trigger "on request", used by backup).
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`]; an I/O error, which sets the unusable latch.
    pub(crate) fn checkpoint(&self) -> Result<checkpoint::Stats> {
        checkpoint::run(&self.core, false)
    }

    /// The shared state.
    pub(crate) fn core(&self) -> &Core {
        &self.core
    }

    /// What recovery did at open.
    pub(crate) fn recovered(&self) -> RecoveryStats {
        self.core.recovered
    }

    /// Fails with [`Error::Unusable`] once any component has set the latch.
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`].
    pub(crate) fn check(&self) -> Result<()> {
        self.core.health.check()
    }

    /// The buffer pool.
    pub(crate) fn pool(&self) -> &Pool {
        &self.core.pool
    }

    /// The data file.
    pub(crate) fn data(&self) -> &Datafile {
        &self.core.data
    }

    /// The memory accountant.
    pub(crate) fn accountant(&self) -> &MemoryAccountant {
        &self.core.accountant
    }

    /// The durable LSN: every WAL record up to it is on stable storage.
    pub(crate) fn durable_lsn(&self) -> &AtomicU64 {
        &self.core.durable_lsn
    }

    /// The trees of the database.
    pub(crate) fn store(&self) -> Store<'_> {
        self.core.store()
    }

    /// [`Engine::store`] for long reads of this handle's request, which fail
    /// with [`Error::Stopped`] at their next page once it is stopped. Not
    /// for a commit or a rollback, which read pages after a stop.
    pub(crate) fn request_store(&self) -> Store<'_> {
        Store {
            status: self.status.as_deref(),
            ..self.core.store()
        }
    }

    /// The `CONTROL` file.
    pub(crate) fn control(&self) -> &Mutex<ControlSlots> {
        &self.core.control
    }

    /// The WAL.
    pub(crate) fn wal(&self) -> &Wal {
        &self.core.wal
    }
}

impl Drop for Engine {
    /// Drop without close (FR-DB-009): the threads stop without a
    /// checkpoint, the clean-shutdown flag stays clear, and the next open
    /// recovers.
    fn drop(&mut self) {
        if self.owner {
            self.stop_threads();
        }
    }
}

/// A random (version 4) UUID (RFC 9562 §5.4): the identity of a database
/// that is created or restored.
pub(crate) fn new_uuid() -> [u8; 16] {
    let mut u: [u8; 16] = rand::random();
    u[6] = (u[6] & 0x0F) | 0x40;
    u[8] = (u[8] & 0x3F) | 0x80;
    u
}

#[cfg(test)]
mod tests;
