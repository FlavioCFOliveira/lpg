//! Results under resource pressure (TS-30 Data boundaries; rmp #469): a
//! read, a spill file, the memory or the disk fails in the middle of a
//! query, an export or a backup.
//!
//! **Oracle.** An error, or the whole result: never a shorter or another
//! one that looks complete. After the fault has gone, the same work gives
//! the whole result again, on the open database or, when the fault made it
//! unusable, after a reopen.
//!
//! Faults: the n-th read, write, creation or reservation of a file fails
//! ([`FaultStorage::fail_nth`]); a read of a file returns fewer bytes, no
//! bytes, or other bytes than the file holds ([`Spoil`]); and memory
//! reservations are refused.
//!
//! The n-th failure over every n is SQLite's `test/ioerr*.test` and
//! `test/malloc*.test` (`do_ioerr_test`, `do_malloc_test`, @ `27b37bc`,
//! public domain), whose oracle is "the error is reported"; the short read
//! is that of Turso's `testing/unreliable-libc` (@ `aa30794`, MIT) and of
//! RocksDB's `FaultInjectionTestFS` read errors, which `db_stress` checks
//! the same way: a read may fail, but not succeed with less (@ `72d4f0b`,
//! Apache-2.0). Studied only.

use std::ffi::OsString;
use std::io;
use std::path::Path;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use crate::ops::bulk::{ExportScope, Format};
use crate::storage::engine::{Engine, Tuning};
use crate::storage::fault::{Crash, Fault, FaultStorage, Kind};
use crate::storage::sort::MIN_MEMORY;
use crate::storage::{Storage, StorageFile, StorageLock};
use crate::sync::atomic::{AtomicU64, Ordering};
use crate::sync::{Arc, Mutex};
use crate::test_support::algo::AllowAll;
use crate::test_support::env::NullSink;
use crate::test_support::model::DEFAULT_GRAPH_PATH;
use crate::test_support::{NoFlush, OWNER, TestContext, lpg_test, wait_until};
use crate::types::Value;
use crate::types::lexical::bit_eq;
use crate::{Database, Entity, IndexKind, Options, Parameters};

const CAP: u64 = 24 << 20;
const NODES: usize = 700;

/// How a [`Spoil`] changes what a read returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lie {
    /// Half the bytes asked for. The contract of `read_at` allows it only at
    /// the end of a file, so an error is a right answer.
    Half,
    /// No bytes, as at the end of the file.
    End,
    /// One bit changed.
    Flip,
    /// The bytes 4 096 further on or back.
    Elsewhere,
}

/// The lie that a [`Spoil`] tells, and at which read of files whose path
/// contains `of`.
#[derive(Debug, Default)]
struct Plan {
    armed: Mutex<Option<(&'static str, u64, Lie)>>,
    /// Reads since it was armed.
    seen: AtomicU64,
    told: AtomicU64,
}

/// A storage whose reads lie once ([`Plan`]).
struct Spoil {
    inner: Arc<FaultStorage>,
    plan: Arc<Plan>,
}

struct SpoilFile {
    inner: Box<dyn StorageFile>,
    path: String,
    plan: Arc<Plan>,
}

impl Spoil {
    fn file(&self, path: &Path, inner: Box<dyn StorageFile>) -> Box<dyn StorageFile> {
        Box::new(SpoilFile {
            inner,
            path: path.to_string_lossy().into_owned(),
            plan: self.plan.clone(),
        })
    }
}

impl Storage for Spoil {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        Ok(self.file(path, self.inner.open(path)?))
    }
    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        Ok(self.file(path, self.inner.create(path)?))
    }
    fn remove(&self, path: &Path) -> io::Result<()> {
        self.inner.remove(path)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.rename(from, to)
    }
    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.rename_noreplace(from, to)
    }
    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        self.inner.list(dir)
    }
    fn exists(&self, path: &Path) -> io::Result<bool> {
        self.inner.exists(path)
    }
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.create_dir(path)
    }
    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        self.inner.sync_dir(dir)
    }
    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn StorageLock>> {
        self.inner.try_lock(path)
    }
    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        self.inner.available_space(dir)
    }
}

impl StorageFile for SpoilFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let armed = *self.plan.armed.lock().expect("the plan");
        let Some((of, n, lie)) = armed.filter(|a| self.path.contains(a.0)) else {
            return self.inner.read_at(buf, offset);
        };
        let _ = of;
        if self.plan.seen.fetch_add(1, Ordering::Relaxed) != n || buf.is_empty() {
            return self.inner.read_at(buf, offset);
        }
        self.plan.told.fetch_add(1, Ordering::Relaxed);
        match lie {
            Lie::Half => {
                let half = buf.len().div_ceil(2);
                self.inner.read_at(&mut buf[..half], offset)
            }
            Lie::End => Ok(0),
            Lie::Flip => {
                let r = self.inner.read_at(buf, offset)?;
                if r > 0 {
                    buf[(n as usize * 977) % r] ^= 1 << (n % 8);
                }
                Ok(r)
            }
            Lie::Elsewhere => {
                let at = if offset >= 4096 {
                    offset - 4096
                } else {
                    offset + 4096
                };
                self.inner.read_at(buf, at)
            }
        }
    }
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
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

/// A node of the data: `uid`, `k` (a small group) and `t` (a text).
struct Node {
    uid: i64,
    k: i64,
    t: String,
}

/// The work a fault interrupts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    /// Query `.0` of [`Bed::queries`], with little memory before it spills
    /// when `.1`.
    Query(usize, bool),
    Export(Format),
    Backup,
}

type Rows = Vec<Vec<Value>>;

/// The database of the test, its data, and the storage that fails.
struct Bed {
    dir: tempfile::TempDir,
    fault: Arc<FaultStorage>,
    plan: Arc<Plan>,
    nodes: Vec<Node>,
    /// `(source, target)` by index in `nodes`.
    edges: Vec<(usize, usize)>,
    queries: Vec<(&'static str, Rows)>,
}

fn int(i: impl TryInto<i64>) -> Value {
    Value::Int(i.try_into().ok().expect("an i64"))
}

impl Bed {
    /// The queries with the rows that the generated data give, sorted.
    fn expect(&mut self) {
        let n = &self.nodes;
        let text = |x: &Node| Value::string(&x.t);
        let mut q: Vec<(&'static str, Rows)> = Vec::new();
        q.push((
            "MATCH (n:N) RETURN n.uid AS a, n.t AS b",
            n.iter().map(|x| vec![int(x.uid), text(x)]).collect(),
        ));
        q.push((
            "MATCH (n:N) RETURN n.uid AS a, n.t AS b ORDER BY b, a",
            n.iter().map(|x| vec![int(x.uid), text(x)]).collect(),
        ));
        q.push((
            "MATCH (n:N) RETURN DISTINCT n.t AS a",
            n.iter()
                .map(|x| x.t.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .iter()
                .map(|t| vec![Value::string(t)])
                .collect(),
        ));
        let mut groups = std::collections::BTreeMap::<i64, (i64, i64)>::new();
        for x in n {
            let g = groups.entry(x.k).or_default();
            *g = (g.0 + 1, g.1 + x.uid);
        }
        q.push((
            "MATCH (n:N) RETURN n.k AS a, COUNT(*) AS b, SUM(n.uid) AS c",
            groups
                .iter()
                .map(|(k, (c, s))| vec![int(*k), int(*c), int(*s)])
                .collect(),
        ));
        // A group per text, more than fit in the least memory.
        let mut texts = std::collections::BTreeMap::<&str, i64>::new();
        for x in n {
            *texts.entry(&x.t).or_default() += x.uid;
        }
        q.push((
            "MATCH (n:N) RETURN n.t AS a, SUM(n.uid) AS b",
            texts
                .iter()
                .map(|(t, s)| vec![Value::string(t), int(*s)])
                .collect(),
        ));
        let uids = |f: &dyn Fn(&Node) -> bool| -> Rows {
            n.iter()
                .filter(|x| f(x))
                .map(|x| vec![int(x.uid)])
                .collect()
        };
        q.push((
            "MATCH (n:N) WHERE n.k = 3 RETURN n.uid AS a",
            uids(&|x| x.k == 3),
        ));
        q.push((
            "MATCH (n:N) WHERE n.k >= 2 AND n.k < 9 RETURN n.uid AS a",
            uids(&|x| (2..9).contains(&x.k)),
        ));
        q.push((
            "MATCH (n) WHERE n.t < 'g' RETURN n.uid AS a",
            uids(&|x| *x.t < *"g"),
        ));
        q.push(("MATCH (n:N) RETURN COUNT(*) AS a", vec![vec![int(n.len())]]));
        let ends = |e: &(usize, usize)| (n[e.0].uid, n[e.1].uid);
        q.push((
            "MATCH (a:N)-[e:E]->(b) RETURN a.uid AS a, b.uid AS b",
            self.edges
                .iter()
                .map(|e| vec![int(ends(e).0), int(ends(e).1)])
                .collect(),
        ));
        q.push((
            "MATCH (a:N)<-[e:E]-(b:N) WHERE a.k = 5 RETURN a.uid AS a, b.uid AS b, b.t AS c",
            self.edges
                .iter()
                .filter(|e| n[e.1].k == 5)
                .map(|e| vec![int(n[e.1].uid), int(n[e.0].uid), text(&n[e.0])])
                .collect(),
        ));
        let mut two: Rows = Vec::new();
        for e in &self.edges {
            // An edge matches once in a pattern (ID086).
            for f in self
                .edges
                .iter()
                .filter(|f| f.0 == e.1 && !std::ptr::eq(*f, e))
            {
                two.push(vec![int(n[e.0].uid), int(n[f.1].uid)]);
            }
        }
        q.push((
            "MATCH (a:N)-[:E]->()-[:E]->(c) RETURN a.uid AS a, c.uid AS b",
            two,
        ));
        // A join on values, which builds a table.
        let mut join: Rows = Vec::new();
        for a in n.iter().filter(|a| a.uid < 60) {
            for b in n
                .iter()
                .filter(|b| b.uid >= 40 && b.uid < 120 && b.k == a.k)
            {
                join.push(vec![int(a.uid), int(b.uid)]);
            }
        }
        q.push((
            "MATCH (a:N), (b:N) WHERE a.k = b.k AND a.uid < 60 AND b.uid >= 40 AND b.uid < 120 \
             RETURN a.uid AS a, b.uid AS b",
            join,
        ));
        for (_, r) in &mut q {
            sort(r);
        }
        self.queries = q;
    }

    /// A new fault storage over the same files, once every database is
    /// closed. The old one keeps the bytes of each removed spill file until
    /// its directory is synced, which lpg never does: 1.8 GB after 80 s of
    /// cases.
    fn renew(&mut self) {
        self.fault
            .crash(Crash::KeepAll)
            .expect("apply what is unsynced");
        self.fault = Arc::new(FaultStorage::new(Box::new(NoFlush)));
        self.fault.skip_device_sync();
    }

    fn open(&self) -> Result<Database, String> {
        let storage = Arc::new(Spoil {
            inner: self.fault.clone(),
            plan: self.plan.clone(),
        });
        let e = Engine::open_tuned(self.dir.path(), storage, CAP, Arc::new(NullSink), tuning())
            .map_err(|e| e.to_string())?;
        crate::tx::tests::pause_gc(&e);
        Ok(Database::wrap(e, Options::new(Arc::new(AllowAll))))
    }

    /// Does `job`; an error, or how its result differs from the whole one.
    async fn run(&self, db: &Database, job: Job, out: &Path) -> Result<Option<String>, String> {
        let s = db
            .session(OWNER, None, None)
            .await
            .map_err(|e| e.to_string())?;
        match job {
            Job::Query(q, spill) => {
                let e = db.engine_handle();
                *e.core().spill_quota_override.lock().expect("a lock") =
                    spill.then_some(MIN_MEMORY);
                let (gql, want) = &self.queries[q];
                let mut st = s
                    .execute(gql, Parameters::new())
                    .await
                    .map_err(|e| e.to_string())?;
                let mut got = Vec::new();
                while let Some(r) = st.next().await.map_err(|e| e.to_string())? {
                    got.push(r);
                }
                if gql.contains("ORDER BY") {
                    let by = |r: &Vec<Value>| match (&r[1], &r[0]) {
                        (Value::String(t), Value::Int(u)) => (t.to_string(), *u),
                        r => panic!("{r:?}"),
                    };
                    if !got.is_sorted_by_key(by) {
                        return Ok(Some(format!("{gql}: out of order")));
                    }
                }
                sort(&mut got);
                let same = got.len() == want.len()
                    && got.iter().zip(want).all(|(a, b)| {
                        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| bit_eq(x, y))
                    });
                Ok((!same).then(|| format!("{gql}: {} rows of {}", got.len(), want.len())))
            }
            Job::Export(format) => {
                let names: &[&str] = if format == Format::Csv {
                    &["n.csv", "e.csv"]
                } else {
                    &["x"]
                };
                let scope = ExportScope::Graph(DEFAULT_GRAPH_PATH.to_owned());
                s.export(scope, format, out, names)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut text = String::new();
                for n in names {
                    let b = std::fs::read(out.join(n)).map_err(|e| format!("no {n}: {e}"))?;
                    text.push_str(&String::from_utf8_lossy(&b));
                }
                // Every text is a word of its own, and there once.
                let texts = text.matches("text-").count();
                let edges = text.matches("edge-").count();
                Ok(
                    (texts != self.nodes.len() || edges != self.edges.len()).then(|| {
                        format!("{format:?}: {texts} nodes and {edges} edges in a finished export")
                    }),
                )
            }
            Job::Backup => {
                db.backup(out).await.map_err(|e| e.to_string())?;
                let to = tempfile::tempdir_in(crate::test_support::graph_base())
                    .map_err(|e| e.to_string())?;
                // What the backup says it holds is read back without faults.
                let e = crate::ops::restore::restore(
                    out,
                    to.path(),
                    Arc::new(NoFlush),
                    CAP,
                    Arc::new(NullSink),
                );
                let e = match e {
                    Ok(e) => e,
                    Err(e) => return Ok(Some(format!("a finished backup is refused: {e}"))),
                };
                let db = Database::wrap(e, Options::new(Arc::new(AllowAll)));
                let r = Box::pin(self.run(&db, Job::Query(0, false), out)).await?;
                Ok(r.map(|r| format!("the restored backup: {r}")))
            }
        }
    }
}

fn tuning() -> Tuning {
    Tuning {
        checkpoint_interval: std::time::Duration::from_secs(3600),
        checkpoint_commits: u64::MAX,
        ..Tuning::default()
    }
}

fn sort(rows: &mut Rows) {
    rows.sort_by_cached_key(|r| format!("{r:?}"));
}

async fn bed(ctx: &mut TestContext) -> Bed {
    let rng = &mut ctx.stream("read-faults");
    let nodes: Vec<Node> = (0..NODES)
        .map(|i| {
            let len = rng.random_range(0..if i % 50 == 3 { 9_000 } else { 60 });
            let c = char::from(rng.random_range(b'a'..=b'p'));
            // One text in ten repeats the one before it.
            Node {
                uid: i as i64,
                k: rng.random_range(0..12),
                t: format!(
                    "{c}text-{}{}",
                    i - usize::from(i % 10 == 9),
                    "z".repeat(len)
                ),
            }
        })
        .collect();
    let edges = (0..NODES * 2)
        .map(|_| (rng.random_range(0..NODES), rng.random_range(0..NODES)))
        .collect();
    let (dirs, _) = super::suite_dirs();
    let mut b = Bed {
        dir: tempfile::tempdir_in(&dirs[0].1).expect("a directory"),
        fault: Arc::new(FaultStorage::new(Box::new(NoFlush))),
        plan: Arc::default(),
        nodes,
        edges,
        queries: Vec::new(),
    };
    b.fault.skip_device_sync();
    b.expect();
    let e = Engine::create_tuned(
        b.dir.path(),
        b.fault.clone(),
        CAP,
        OWNER,
        Arc::new(NullSink),
        tuning(),
    )
    .expect("create");
    let db = Database::wrap(e, Options::new(Arc::new(AllowAll)));
    let s = db.session(OWNER, None, None).await.expect("a session");
    let list = |v: Vec<Vec<(&str, Value)>>| {
        let v: Vec<Value> = v
            .into_iter()
            .map(|f| {
                let f: Vec<_> = f.into_iter().map(|(k, v)| (Arc::from(k), v)).collect();
                Value::Record(f.into())
            })
            .collect();
        Parameters::from([("rows".to_owned(), Value::List(v.into()))])
    };
    let n = b
        .nodes
        .iter()
        .map(|x| {
            vec![
                ("u", int(x.uid)),
                ("k", int(x.k)),
                ("t", Value::string(&x.t)),
            ]
        })
        .collect();
    let gql = "FOR r IN $rows INSERT (:N {uid: r.u, k: r.k, t: r.t})";
    s.execute(gql, list(n)).await.expect("insert the nodes");
    for key in ["uid", "k"] {
        s.create_index(
            DEFAULT_GRAPH_PATH,
            IndexKind::Range,
            Entity::Node,
            "N",
            &[key],
        )
        .await
        .expect("an index");
    }
    let e = db.engine_handle();
    wait_until("the indexes are ONLINE", || {
        let online = crate::index::State::Online;
        e.core()
            .catalog
            .schema()
            .values()
            .all(|d| d.state == online)
    });
    drop(e);
    let m = b
        .edges
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let name = Value::string(&format!("edge-{i}"));
            vec![("a", int(x.0)), ("b", int(x.1)), ("n", name)]
        })
        .collect();
    let gql = "FOR r IN $rows MATCH (a:N), (b:N) WHERE a.uid = r.a AND b.uid = r.b \
               INSERT (a)-[:E {n: r.n}]->(b)";
    s.execute(gql, list(m)).await.expect("insert the edges");
    drop(s);
    db.close().await.expect("close");
    b
}

/// A fault of a case.
#[derive(Debug, Clone, Copy)]
enum Harm {
    Nth(Kind, Fault),
    /// A lie in a file whose path holds the text.
    Lie(&'static str, Lie),
    /// One reservation of memory in this many is refused.
    Memory(u32),
}

/// Runs `cases` cases; `spare` gives the number of the call that fails.
async fn sweep(ctx: &mut TestContext, cases: usize) {
    let mut b = bed(ctx).await;
    let mut jobs: Vec<Job> = (0..b.queries.len())
        .flat_map(|q| [Job::Query(q, false), Job::Query(q, true)])
        .collect();
    jobs.extend(
        [
            Format::Dump,
            Format::Csv,
            Format::JsonLines,
            Format::GraphMl,
        ]
        .map(Job::Export),
    );
    jobs.push(Job::Backup);
    let harms = [
        Harm::Nth(Kind::ReadAt, Fault::Eio),
        Harm::Nth(Kind::ReadAt, Fault::Eio),
        Harm::Nth(Kind::ReadAt, Fault::Interrupted),
        Harm::Nth(Kind::WriteAt, Fault::NoSpace),
        Harm::Nth(Kind::WriteAt, Fault::Eio),
        Harm::Nth(Kind::Create, Fault::NoSpace),
        Harm::Nth(Kind::Reserve, Fault::NoSpace),
        Harm::Lie("data-", Lie::Half),
        Harm::Lie("data-", Lie::End),
        Harm::Lie("data-", Lie::Flip),
        Harm::Lie("data-", Lie::Elsewhere),
        Harm::Lie("/tmp/", Lie::Half),
        Harm::Lie("/tmp/", Lie::End),
        Harm::Lie("/tmp/", Lie::Flip),
        Harm::Lie("/tmp/", Lie::Elsewhere),
        Harm::Memory(4),
        Harm::Memory(60),
        Harm::Memory(1000),
    ];
    let out = || tempfile::tempdir_in(crate::test_support::graph_base()).expect("a directory");
    // Without a fault each job gives the whole result; its calls of each
    // kind bound where a fault falls.
    let mut calls: Vec<Vec<u64>> = Vec::new();
    let kinds = [Kind::ReadAt, Kind::WriteAt, Kind::Create, Kind::Reserve];
    let mut lies: Vec<[u64; 2]> = Vec::new();
    for &job in &jobs {
        let mut per = [0; 2];
        let mut n = Vec::new();
        for (i, of) in ["data-", "/tmp/"].into_iter().enumerate() {
            let db = b.open().expect("open");
            b.plan.seen.store(0, Ordering::Relaxed);
            *b.plan.armed.lock().expect("the plan") = Some((of, u64::MAX, Lie::Half));
            let before = kinds.map(|k| b.fault.count(k));
            let r = b.run(&db, job, out().path()).await;
            assert_eq!(r, Ok(None), "{job:?} without a fault");
            n = kinds
                .iter()
                .zip(before)
                .map(|(&k, x)| b.fault.count(k) - x)
                .collect();
            per[i] = b.plan.seen.load(Ordering::Relaxed);
            db.close().await.expect("close");
        }
        *b.plan.armed.lock().expect("the plan") = None;
        calls.push(n);
        lies.push(per);
    }
    let spills = lies.iter().filter(|l| l[1] > 0).count();
    assert!(
        spills >= 3,
        "only {spills} jobs read a temporary file: {lies:?}"
    );
    let (mut failed, mut whole, mut struck) = (0, 0, 0);
    let mut wrong = Vec::new();
    for i in 0..cases {
        let rng: &mut ChaCha8Rng = &mut ctx.stream(&format!("read-fault-{i}"));
        let (j, harm) = loop {
            let j = rng.random_range(0..jobs.len());
            let harm = harms[rng.random_range(0..harms.len())];
            let reach = match harm {
                Harm::Nth(k, _) => {
                    calls[j][kinds.iter().position(|x| *x == k).expect("a kind counted")]
                }
                Harm::Lie(of, _) => lies[j][usize::from(of != "data-")],
                Harm::Memory(_) => 1,
            };
            if reach > 0 {
                break (j, (harm, rng.random_range(0..reach)));
            }
        };
        let (job, (harm, n)) = (jobs[j], harm);
        // Kept until the storage is renewed: a failed backup leaves files
        // with unsynced writes, which the renewal applies.
        let outs = [out(), out(), out()];
        let db = b.open().expect("open");
        let e = db.engine_handle();
        let told = b.plan.told.load(Ordering::Relaxed);
        match harm {
            Harm::Nth(k, f) => b.fault.fail_nth(k, b.fault.count(k) + n + 1, f),
            Harm::Lie(of, lie) => {
                b.plan.seen.store(0, Ordering::Relaxed);
                *b.plan.armed.lock().expect("the plan") = Some((of, n, lie));
            }
            Harm::Memory(one_in) => {
                let rng = ctx.stream(&format!("cranky-{i}"));
                e.core()
                    .accountant
                    .set_cranky(Some((1.0 / f64::from(one_in), rng)));
            }
        }
        let r = b.run(&db, job, outs[0].path()).await;
        struck += b.plan.told.load(Ordering::Relaxed) - told;
        *b.plan.armed.lock().expect("the plan") = None;
        b.fault.clear_faults();
        e.core().accountant.set_cranky(None);
        drop(e);
        let what = format!("case {i}: {job:?}, {harm:?} at {n}");
        match r {
            Ok(None) => whole += 1,
            Ok(Some(d)) => wrong.push(format!("{what}: {d}")),
            Err(_) => failed += 1,
        }
        // The same work without the fault, on the open database, or on a
        // reopened one when this one became unusable.
        let again = b.run(&db, job, outs[1].path()).await;
        let usable = again.is_ok();
        if let Ok(Some(d)) = again {
            wrong.push(format!("{what}: then, without the fault: {d}"));
        }
        let _ = db.close().await;
        if !usable {
            match b.open() {
                Err(e) => wrong.push(format!("{what}: it does not open again: {e}")),
                Ok(db) => {
                    let r = b.run(&db, job, outs[2].path()).await;
                    if r != Ok(None) {
                        wrong.push(format!("{what}: after a reopen: {r:?}"));
                    }
                    let p = db.check_integrity().await.expect("the check").problems;
                    if !p.is_empty() {
                        wrong.push(format!("{what}: the check after a reopen: {p:?}"));
                    }
                    let _ = db.close().await;
                }
            }
        }
        if wrong.len() > 12 {
            break;
        }
        b.renew();
        drop(outs);
    }
    eprintln!(
        "NOTE: read faults: {cases} cases, {failed} errors, {whole} whole results, {struck} lies told"
    );
    assert!(failed > cases / 10, "only {failed} of {cases} cases failed");
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

lpg_test! {
    /// A fault in the middle of a query, an export or a backup is an error
    /// or changes nothing.
    async fn a_fault_while_reading_never_shortens_a_result(ctx) {
        let n = ctx.at_least(80);
        let n = if ctx.config.nightly { n * 40 } else { n };
        sweep(ctx, n).await;
    }
}
