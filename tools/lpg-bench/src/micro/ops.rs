//! Storage I/O, database files and maintenance micro-benchmarks (rmp
//! #122). Ports of lpg's laboratory workloads `src/lab/storage.rs` (task
//! #11), `src/lab/files.rs` (task #12), `src/lab/backup.rs` (task #18)
//! and `src/lab/migrate.rs` (task #19), removed by rmp #122.
//!
//! | Benchmark | Operation | Result check |
//! |---|---|---|
//! | `storage.read` | `read_at` of one 8 KiB page of a `pages`-page file (default 1 GiB) through lpg's `Storage`; `os:warm`: uniform pages of a resident file; `os:cold`: distinct pages of a seeded permutation, the file evicted before each batch | every page read holds its page number |
//! | `storage.write_sync` | sequential 8 KiB `write_at` and `sync_data` into a new reserved file | every page reads back its number |
//! | `files.create` | create a database (memory cap 64 MiB) in an empty directory | the integrity check passes |
//! | `files.open` | open a database just created and dropped (the laboratory's sequence) | the integrity check passes |
//! | `files.grow` | grow the data file by one extent (`ensure` of one page beyond the reserve) | the reserve grows at each operation |
//! | `backup` | online backup of a database of `gib` GiB (a bulk-built tree of 400-byte values, then 2 000 one-page commits) into an empty directory; `load:busy`: 4 threads commit one-page batches meanwhile | the artefact restores with every entry (checked in `prepare`); each backup copies at least the data pages |
//! | `restore` | restore that artefact into an empty directory and open it | the restored tree holds every entry |
//! | `migrate` | migrate the closed database from the test-only format 0 to the current format (TS-28; the database is rewritten in format 0 before each batch) | every page converted; the database opens in the current format with every entry (checked in `prepare`) |

use std::hint::black_box;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use lpg::bench::engine::{
    Engine, FORMAT_VERSION, Put, Tree, downgrade_to_format_0, format_version,
    migrate_from_format_0, restore,
};
use lpg::bench::tuning::Tuning;
use lpg::storage::StorageFile;
use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::{Bench, Cx, Done, OrFail, Params, evict, expect_eq, fresh_dir, wrong};
use crate::feeds::synthetic::Sampler;
use crate::task::TaskError;

const PAGE: u64 = 8192;
/// Memory cap of the files benchmarks (the laboratory's).
const FILES_CAP: u64 = 64 << 20;
/// Memory cap of the backup and migration databases (the laboratory's).
const CAP: u64 = 1 << 30;
/// Bytes per entry the laboratory sized its databases with.
const ENTRY_BYTES: u64 = 440;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Read,
    WriteSync,
    Create,
    Open,
    Grow,
    Backup,
    Restore,
    Migrate,
}

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    let kind = match name {
        "storage.read" => Kind::Read,
        "storage.write_sync" => Kind::WriteSync,
        "files.create" => Kind::Create,
        "files.open" => Kind::Open,
        "files.grow" => Kind::Grow,
        "backup" => Kind::Backup,
        "restore" => Kind::Restore,
        "migrate" => Kind::Migrate,
        _ => return None,
    };
    Some(OpsBench::new(kind, p).map(|b| Box::new(b) as Box<dyn Bench>))
}

struct OpsBench {
    kind: Kind,
    pages: u64,
    cold: bool,
    busy: bool,
    entries: u64,
    file: Option<Box<dyn StorageFile>>,
    order: Vec<u64>,
    at: usize,
    sampler: Option<Sampler>,
    buf: Vec<u8>,
    engine: Option<Engine>,
    restored: Option<Engine>,
    tree: Option<Tree>,
    target: PathBuf,
    reserved: u64,
    copied: u64,
    run_no: u64,
}

impl OpsBench {
    fn new(kind: Kind, p: &mut Params) -> Result<OpsBench, String> {
        let mut b = OpsBench {
            kind,
            pages: 131_072,
            cold: false,
            busy: false,
            entries: 0,
            file: None,
            order: Vec::new(),
            at: 0,
            sampler: None,
            buf: vec![0; PAGE as usize],
            engine: None,
            restored: None,
            tree: None,
            target: PathBuf::new(),
            reserved: 0,
            copied: 0,
            run_no: 0,
        };
        match kind {
            Kind::Read => {
                b.pages = p.get("pages", 131_072u64)?;
                b.cold = p.choice("os", &["warm", "cold"], "warm")? == "cold";
            }
            Kind::Backup | Kind::Restore | Kind::Migrate => {
                let gib = p.get("gib", 1u64)?;
                b.entries = (gib << 30) / ENTRY_BYTES;
                if kind == Kind::Backup {
                    b.busy = p.choice("load", &["idle", "busy"], "idle")? == "busy";
                }
            }
            Kind::WriteSync | Kind::Create | Kind::Open | Kind::Grow => {}
        }
        if b.pages < 2
            || (matches!(kind, Kind::Backup | Kind::Restore | Kind::Migrate) && b.entries == 0)
        {
            return Err("needs pages >= 2 and gib >= 1".to_owned());
        }
        Ok(b)
    }

    fn engine(&self) -> Result<&Engine, TaskError> {
        self.engine
            .as_ref()
            .ok_or_else(|| TaskError::Fatal("not prepared".into()))
    }

    fn read_page(f: &dyn StorageFile, buf: &mut [u8], p: u64) -> Result<u64, TaskError> {
        let n = f.read_at(buf, p * PAGE).or_fail("read_at")?;
        if n != buf.len() {
            return Err(wrong(format!("a short read of page {p}: {n} bytes")));
        }
        let mut w = [0u8; 8];
        w.copy_from_slice(&buf[..8]);
        Ok(u64::from(u64::from_le_bytes(w) == p))
    }

    /// The database of the backup, restore and migration benchmarks: a
    /// bulk-built tree of `entries` 400-byte values.
    fn bulk_db(&mut self, cx: &Cx<'_>) -> Result<PathBuf, TaskError> {
        let dir = fresh_dir(cx.env, "db")?;
        let e = Engine::create(
            &dir,
            cx.env.storage.clone(),
            CAP,
            cx.env.sink.clone(),
            Tuning::default(),
        )
        .or_fail("create")?;
        let value = if self.kind == Kind::Migrate {
            [3u8; 400]
        } else {
            [1u8; 400]
        };
        let tree = e
            .bulk_build_counting(self.entries, &value)
            .or_fail("bulk build")?;
        self.tree = Some(tree);
        self.engine = Some(e);
        Ok(dir)
    }

    /// Entries of `tree` in `e`, from the integrity check, which must pass.
    fn entries_of(e: &Engine, tree: Tree) -> Result<u64, TaskError> {
        let r = e.check().or_fail("integrity check")?;
        if !r.problems.is_empty() {
            return Err(wrong(format!("integrity check: {:?}", r.problems)));
        }
        r.trees
            .iter()
            .find(|t| t.id == tree.id())
            .map(|t| t.entries)
            .ok_or_else(|| wrong("the tree is missing"))
    }

    /// One one-page commit at a random key.
    fn one_commit(e: &Engine, tree: Tree, n: u64, rng: &mut ChaCha8Rng) -> Result<(), TaskError> {
        let k = rng.random_range(0..n).to_be_bytes();
        e.commit(&[Put {
            tree,
            key: &k,
            value: Some(&[2; 400]),
            stamp: 0,
        }])
        .or_fail("commit")
    }
}

impl Bench for OpsBench {
    fn publish_metrics(&self) {
        super::publish_engine(self.engine.as_ref());
        super::publish_engine(self.restored.as_ref());
    }

    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        match self.kind {
            Kind::Read => {
                let path = cx.env.dir.join("data");
                let f = cx.env.storage.create(&path).or_fail("create")?;
                f.reserve(0, self.pages * PAGE).or_fail("reserve")?;
                let mut chunk = vec![0u8; (128 * PAGE) as usize];
                for c in 0..self.pages.div_ceil(128) {
                    for (i, page) in chunk.chunks_mut(PAGE as usize).enumerate() {
                        page[..8].copy_from_slice(&(c * 128 + i as u64).to_le_bytes());
                    }
                    let n = (self.pages - c * 128).min(128);
                    f.write_at(&chunk[..(n * PAGE) as usize], c * 128 * PAGE)
                        .or_fail("write_at")?;
                }
                f.sync_data().or_fail("sync_data")?;
                let mut ok = 0u64;
                // One untimed pass: every page resident (warm) and checked.
                for p in 0..self.pages {
                    ok += Self::read_page(&*f, &mut self.buf, p)?;
                }
                expect_eq("pages holding their number", ok, self.pages)?;
                if self.cold {
                    self.order = (0..self.pages).collect();
                    let mut rng = ChaCha8Rng::seed_from_u64(12);
                    for i in (1..self.order.len()).rev() {
                        self.order.swap(i, rng.random_range(0..=i));
                    }
                } else {
                    self.sampler = Some(Sampler::new(self.pages, 0.0, 11));
                }
                self.file = Some(f);
                Ok(format!(
                    "{} pages of {PAGE} B written and read back",
                    self.pages
                ))
            }
            Kind::WriteSync => {
                self.before(cx, 100)?;
                let d = self.run(cx, 100)?;
                self.after(cx, 100, d)?;
                Ok("100 synced pages read back".to_owned())
            }
            Kind::Create | Kind::Open | Kind::Grow => {
                if self.kind == Kind::Grow {
                    let dir = fresh_dir(cx.env, "db")?;
                    self.engine = Some(
                        Engine::create(
                            &dir,
                            cx.env.storage.clone(),
                            FILES_CAP,
                            cx.env.sink.clone(),
                            Tuning::default(),
                        )
                        .or_fail("create")?,
                    );
                }
                self.before(cx, 1)?;
                let d = self.run(cx, 1)?;
                self.after(cx, 1, d)?;
                Ok("one operation checked".to_owned())
            }
            Kind::Backup | Kind::Restore => {
                self.bulk_db(cx)?;
                let (e, tree) = (
                    self.engine()?,
                    self.tree
                        .ok_or_else(|| TaskError::Fatal("no tree".into()))?,
                );
                let mut rng = ChaCha8Rng::seed_from_u64(1);
                for _ in 0..2_000 {
                    Self::one_commit(e, tree, self.entries, &mut rng)?;
                }
                // The check: a backup that restores with every entry.
                let art = fresh_dir(cx.env, "artefact")?;
                let st = e.backup(&art).or_fail("backup")?;
                let dst = fresh_dir(cx.env, "restored")?;
                let r = restore(&art, &dst, cx.env.storage.clone(), CAP, cx.env.sink.clone())
                    .or_fail("restore")?;
                expect_eq(
                    "entries of the restored tree",
                    Self::entries_of(&r, tree)?,
                    self.entries,
                )?;
                r.close().or_fail("close")?;
                self.copied = st.copied;
                cx.run.log(&format!(
                    "micro: the checked backup copied {} B, {} WAL bytes",
                    st.copied, st.wal_bytes
                ));
                Ok(format!("a backup restores all {} entries", self.entries))
            }
            Kind::Migrate => {
                let dir = self.bulk_db(cx)?;
                let tree = self
                    .tree
                    .ok_or_else(|| TaskError::Fatal("no tree".into()))?;
                self.engine
                    .take()
                    .ok_or_else(|| TaskError::Fatal("no engine".into()))?
                    .close()
                    .or_fail("close")?;
                self.before(cx, 1)?;
                let d = self.run(cx, 1)?;
                self.after(cx, 1, d)?;
                let e = Engine::open(
                    &dir,
                    cx.env.storage.clone(),
                    CAP,
                    cx.env.sink.clone(),
                    Tuning::default(),
                )
                .or_fail("open the migrated database")?;
                expect_eq(
                    "entries after the migration",
                    Self::entries_of(&e, tree)?,
                    self.entries,
                )?;
                e.close().or_fail("close")?;
                cx.run.log(&format!(
                    "micro: the checked migration converted {} pages",
                    d.result
                ));
                Ok(format!(
                    "migrated from format 0; all {} entries read back",
                    self.entries
                ))
            }
        }
    }

    fn before(&mut self, cx: &Cx<'_>, batch: u64) -> Result<(), TaskError> {
        self.run_no += 1;
        match self.kind {
            Kind::Read if self.cold => evict(&cx.env.dir.join("data"))?,
            Kind::WriteSync => {
                self.file = None;
                let path = cx.env.dir.join("wal");
                match cx.env.storage.remove(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(super::failed("remove", e)),
                }
                let f = cx.env.storage.create(&path).or_fail("create")?;
                f.reserve(0, batch * PAGE).or_fail("reserve")?;
                f.sync_data().or_fail("sync_data")?;
                cx.env.storage.sync_dir(&cx.env.dir).or_fail("sync_dir")?;
                self.file = Some(f);
            }
            Kind::Create => {
                self.engine = None;
                self.target = fresh_dir(cx.env, "db")?;
            }
            Kind::Open => {
                self.engine = None;
                let dir = fresh_dir(cx.env, "db")?;
                // Created, then dropped: the laboratory's sequence.
                drop(
                    Engine::create(
                        &dir,
                        cx.env.storage.clone(),
                        FILES_CAP,
                        cx.env.sink.clone(),
                        Tuning::default(),
                    )
                    .or_fail("create")?,
                );
                self.target = dir;
            }
            Kind::Grow => self.reserved = self.engine()?.reserved_pages(),
            Kind::Backup | Kind::Restore => {
                self.restored = None;
                self.target = fresh_dir(cx.env, "target")?;
            }
            Kind::Migrate => {
                let dir = cx.env.dir.join("db");
                if format_version(&dir, &*cx.env.storage).or_fail("format version")? != 0 {
                    downgrade_to_format_0(&dir, &*cx.env.storage).or_fail("rewrite in format 0")?;
                }
            }
            Kind::Read => {}
        }
        Ok(())
    }

    fn run(&mut self, cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        match self.kind {
            Kind::Read => {
                let f = self
                    .file
                    .as_deref()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let mut ok = 0u64;
                for _ in 0..batch {
                    let p = if self.cold {
                        let p = self.order[self.at];
                        self.at = (self.at + 1) % self.order.len();
                        p
                    } else {
                        self.sampler.as_mut().map_or(0, Sampler::node)
                    };
                    ok += Self::read_page(f, black_box(&mut self.buf), p)?;
                }
                Ok(Done {
                    ops: batch,
                    result: ok,
                })
            }
            Kind::WriteSync => {
                let f = self
                    .file
                    .as_deref()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let mut page = vec![0x5au8; PAGE as usize];
                for i in 0..batch {
                    page[..8].copy_from_slice(&i.to_le_bytes());
                    f.write_at(&page, i * PAGE).or_fail("write_at")?;
                    f.sync_data().or_fail("sync_data")?;
                }
                Ok(Done {
                    ops: batch,
                    result: batch,
                })
            }
            Kind::Create => {
                let e = Engine::create(
                    &self.target,
                    cx.env.storage.clone(),
                    FILES_CAP,
                    cx.env.sink.clone(),
                    Tuning::default(),
                )
                .or_fail("create")?;
                self.engine = Some(e);
                Ok(Done { ops: 1, result: 1 })
            }
            Kind::Open => {
                let e = Engine::open(
                    &self.target,
                    cx.env.storage.clone(),
                    FILES_CAP,
                    cx.env.sink.clone(),
                    Tuning::default(),
                )
                .or_fail("open")?;
                self.engine = Some(e);
                Ok(Done { ops: 1, result: 1 })
            }
            Kind::Grow => {
                let e = self.engine()?;
                let mut grown = 0u64;
                for _ in 0..batch {
                    let before = e.reserved_pages();
                    // One page more than is reserved: exactly one new extent.
                    e.ensure_unused(e.unused_pages() + 1).or_fail("ensure")?;
                    grown += u64::from(e.reserved_pages() > before);
                }
                Ok(Done {
                    ops: batch,
                    result: grown,
                })
            }
            Kind::Backup => {
                let (e, tree) = (
                    self.engine()?,
                    self.tree
                        .ok_or_else(|| TaskError::Fatal("no tree".into()))?,
                );
                let stop = AtomicBool::new(false);
                let (busy, n, target, seed) = (self.busy, self.entries, &self.target, self.run_no);
                let r = std::thread::scope(|s| {
                    let hs: Vec<_> = (0..if busy { 4u64 } else { 0 })
                        .map(|th| {
                            let stop = &stop;
                            s.spawn(move || {
                                // rmp #308: the thread reports its off-CPU time when it ends.
                                let _life = crate::probes::offcpu::Life::start();
                                let mut rng = ChaCha8Rng::seed_from_u64(seed * 100 + th);
                                while !stop.load(Ordering::Relaxed) {
                                    Self::one_commit(e, tree, n, &mut rng)?;
                                }
                                Ok::<(), TaskError>(())
                            })
                        })
                        .collect();
                    let st = e.backup(target).or_fail("backup");
                    stop.store(true, Ordering::Relaxed);
                    for h in hs {
                        h.join().unwrap_or_else(|_| {
                            Err(TaskError::Fatal("a commit thread panicked".into()))
                        })?;
                    }
                    st
                })?;
                Ok(Done {
                    ops: 1,
                    result: r.copied,
                })
            }
            Kind::Restore => {
                let art = cx.env.dir.join("artefact");
                let r = restore(
                    &art,
                    &self.target,
                    cx.env.storage.clone(),
                    CAP,
                    cx.env.sink.clone(),
                )
                .or_fail("restore")?;
                self.restored = Some(r);
                Ok(Done { ops: 1, result: 1 })
            }
            Kind::Migrate => {
                let dir = cx.env.dir.join("db");
                let m = migrate_from_format_0(&dir, &*cx.env.storage)
                    .or_fail("migrate")?
                    .ok_or_else(|| wrong("the database was already in the current format"))?;
                Ok(Done {
                    ops: 1,
                    result: m.pages,
                })
            }
        }
    }

    fn after(&mut self, cx: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        match self.kind {
            Kind::Read => expect_eq("pages holding their number", done.result, batch),
            Kind::WriteSync => {
                let f = self
                    .file
                    .as_deref()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let mut ok = 0u64;
                for p in 0..batch {
                    ok += Self::read_page(f, &mut self.buf, p)?;
                }
                expect_eq("synced pages reading back their number", ok, batch)
            }
            Kind::Create | Kind::Open => {
                let e = self
                    .engine
                    .take()
                    .ok_or_else(|| TaskError::Fatal("no engine".into()))?;
                let r = e.check().or_fail("integrity check")?;
                if !r.problems.is_empty() {
                    return Err(wrong(format!("integrity check: {:?}", r.problems)));
                }
                drop(e);
                Ok(())
            }
            Kind::Grow => {
                expect_eq("operations that grew the reserve", done.result, batch)?;
                if self.engine()?.reserved_pages() <= self.reserved {
                    return Err(wrong("the reserve did not grow"));
                }
                Ok(())
            }
            Kind::Backup => {
                let floor = self.engine()?.page_count() * PAGE;
                if done.result < floor {
                    return Err(wrong(format!(
                        "a backup copied {} B, less than the {floor} B of data pages",
                        done.result
                    )));
                }
                Ok(())
            }
            Kind::Restore => {
                let e = self
                    .restored
                    .take()
                    .ok_or_else(|| TaskError::Fatal("nothing restored".into()))?;
                let tree = self
                    .tree
                    .ok_or_else(|| TaskError::Fatal("no tree".into()))?;
                expect_eq(
                    "entries of the restored tree",
                    Self::entries_of(&e, tree)?,
                    self.entries,
                )?;
                e.close().or_fail("close")
            }
            Kind::Migrate => {
                if done.result == 0 {
                    return Err(wrong("a migration converted no page"));
                }
                let dir = cx.env.dir.join("db");
                expect_eq(
                    "format version after the migration",
                    format_version(&dir, &*cx.env.storage).or_fail("format version")?,
                    FORMAT_VERSION,
                )
            }
        }
    }

    fn fixed_batch(&self) -> Option<u64> {
        matches!(
            self.kind,
            Kind::Create | Kind::Open | Kind::Backup | Kind::Restore | Kind::Migrate
        )
        .then_some(1)
    }
}
