//! The workloads whose durability is verified, and the check of what a
//! power cut may leave of each.
//!
//! A workload counts, per writer, the steps whose call has returned. A
//! marker thread writes those counts into the write log ([`crate::mark`]).
//! It reads them before it writes the mark, so every step a mark counts had
//! returned before the mark, and its data must be on the device at every
//! later point of the log. A step not counted may be there whole, or not at
//! all.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use lpg::auth::{Action, Authoriser, BoxFuture, Object};
use lpg::storage::FsStorage;
use lpg::{
    Database, Entity, Format, ImportMode, ImportRequest, ImportTarget, IndexKind, InputFile,
    Limits, Options, Parameters, Session, TransactionOptions, Value,
};

use crate::Res;

/// The memory cap: small, so that the engine evicts, spills and re-applies.
const CAP: u64 = 64 << 20;
const GRAPH: &str = "/public/lpg";

/// `commits`: writers, and transactions of each.
const WRITERS: usize = 8;
const COMMITS: i64 = 60;
/// `spill`: large transactions, statements of each, nodes per statement.
const LARGE: i64 = 3;
const STATEMENTS: i64 = 40;
const PER_STATEMENT: i64 = 1500;
/// `checkpoint`: writers, updates of each, bytes of a value. Their log is
/// about 1.4 GB, over twice the 512 MiB at which the engine checkpoints
/// and recycles segments.
const UPDATERS: usize = 4;
const UPDATES: i64 = 1400;
const VALUE: usize = 256 << 10;
/// `load`: nodes of the initial load, about 120 MB on disk, so that the
/// data file grows by more than one 64 MiB extent, and of the commit after.
const LOADED: i64 = 200_000;
const ADDED: i64 = 20_000;
/// `backup`: nodes before the backup, and small commits after it.
const KEPT: i64 = 5_000;
const AFTER: i64 = 30;

struct AllowAll;

impl Authoriser for AllowAll {
    fn authorise<'a>(
        &'a self,
        _: &'a str,
        _: Action,
        _: &'a Object,
        _: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn options() -> Options {
    Options::new(Arc::new(AllowAll))
}

fn runtime() -> Res<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_time()
        .build()
        .map_err(text)
}

async fn session(db: &Database) -> Res<Session> {
    db.session("root", None, None).await.map_err(text)
}

async fn rows(s: &Session, gql: &str, p: Parameters) -> Result<Vec<Vec<Value>>, lpg::Error> {
    let mut st = s.execute(gql, p).await?;
    let mut out = Vec::new();
    while let Some(r) = st.next().await? {
        out.push(r);
    }
    Ok(out)
}

async fn ints(s: &Session, gql: &str) -> Res<Vec<Vec<i64>>> {
    let out = rows(s, gql, Parameters::new())
        .await
        .map_err(|e| format!("{gql}: {e}"))?;
    out.iter()
        .map(|r| {
            r.iter()
                .map(|v| match v {
                    Value::Int(i) => Ok(*i),
                    other => Err(format!("{gql}: {other:?} is not an integer")),
                })
                .collect()
        })
        .collect()
}

async fn count(s: &Session, gql: &str) -> Res<i64> {
    let r = ints(s, gql).await?;
    r.first()
        .and_then(|r| r.first())
        .copied()
        .ok_or_else(|| format!("{gql}: no row"))
}

/// The steps returned so far, per writer.
type Acks = Arc<Vec<AtomicU64>>;

fn marks(acks: &Acks) -> String {
    let v: Vec<String> = acks
        .iter()
        .map(|a| a.load(Ordering::SeqCst).to_string())
        .collect();
    format!("acks:{}", v.join(","))
}

/// Runs workload `name` on the file system mounted at `mount`.
pub(crate) fn run(name: &str, mount: &Path, seed: u64) -> Res<()> {
    let writers = match name {
        "commits" => WRITERS,
        "checkpoint" => UPDATERS,
        "spill" | "load" | "backup" => 1,
        _ => return Err(format!("no workload {name}")),
    };
    let acks: Acks = Arc::new((0..writers).map(|_| AtomicU64::new(0)).collect());
    runtime()?.block_on(async {
        let dir = mount.join("db");
        std::fs::create_dir(&dir).map_err(text)?;
        let db = Database::create(&dir, Arc::new(FsStorage), CAP, "root", options())
            .await
            .map_err(text)?;
        crate::mark(&marks(&acks))?;
        let stop = Arc::new(AtomicBool::new(false));
        let marker = {
            let (acks, stop) = (acks.clone(), stop.clone());
            std::thread::spawn(move || -> Res<()> {
                let mut last = String::new();
                loop {
                    let ending = stop.load(Ordering::SeqCst);
                    let now = marks(&acks);
                    if now != last {
                        crate::mark(&now)?;
                        last = now;
                    }
                    if ending {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            })
        };
        let done = match name {
            "commits" => commits(&db, &acks).await,
            "spill" => spill(&db, &acks[0]).await,
            "checkpoint" => checkpoint(&db, &acks).await,
            "load" => load(&db, &acks[0]).await,
            _ => backup(&db, mount, &acks[0]).await,
        };
        stop.store(true, Ordering::SeqCst);
        marker.join().map_err(|_| "the marker panicked")??;
        done?;
        // Half of the seeds end with a clean close, whose writes are then
        // verified too; the others leave the last ones to the cut.
        if seed.is_multiple_of(2) {
            db.close().await.map_err(text)?;
        }
        Ok(())
    })
}

/// Runs `f` for each writer in a task and session of its own.
async fn each<F, Fut>(db: &Database, writers: usize, f: F) -> Res<()>
where
    F: Fn(usize, Session) -> Fut,
    Fut: Future<Output = Res<()>> + Send + 'static,
{
    let mut tasks = Vec::new();
    for w in 0..writers {
        tasks.push(tokio::spawn(f(w, session(db).await?)));
    }
    for t in tasks {
        t.await.map_err(text)??;
    }
    Ok(())
}

/// Small concurrent transactions of two statements: a counter is updated in
/// place and three nodes are added.
async fn commits(db: &Database, acks: &Acks) -> Res<()> {
    let s = session(db).await?;
    for w in 0..WRITERS {
        let gql = format!("INSERT (:C{w} {{v: 0}})");
        rows(&s, &gql, Parameters::new()).await.map_err(text)?;
    }
    let acks = acks.clone();
    each(db, WRITERS, move |w, s| {
        let acks = acks.clone();
        async move {
            for k in 1..=COMMITS {
                loop {
                    match one_commit(&s, w, k).await {
                        Ok(()) => break,
                        // 40xxx: a serialisation failure; run it again.
                        Err(e) if e.code().starts_with("40") => {}
                        Err(e) => return Err(format!("writer {w}: {e}")),
                    }
                }
                acks[w].fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }
    })
    .await
}

async fn one_commit(s: &Session, w: usize, k: i64) -> Result<(), lpg::Error> {
    let tx = s.begin(TransactionOptions::default()).await?;
    let set = format!("MATCH (c:C{w}) SET c.v = {k}");
    let add = format!("INSERT (:R{w} {{k: {k}}}), (:R{w} {{k: {k}}}), (:R{w} {{k: {k}}})");
    for gql in [set, add] {
        let mut st = tx.execute(&gql, Parameters::new()).await?;
        while st.next().await?.is_some() {}
    }
    tx.commit().await
}

/// Transactions larger than their memory limit, which spill and are
/// applied after their log records are durable.
async fn spill(db: &Database, ack: &AtomicU64) -> Res<()> {
    let s = session(db).await?;
    s.set_limits(Limits {
        memory: Some(8 << 20),
        ..Limits::default()
    });
    for b in 1..=LARGE {
        let tx = s.begin(TransactionOptions::default()).await.map_err(text)?;
        for n in 0..STATEMENTS {
            let ids = (0..PER_STATEMENT).map(|i| Value::Int(n * PER_STATEMENT + i));
            let p = Parameters::from([
                ("ids".to_owned(), Value::List(ids.collect())),
                ("p".to_owned(), Value::String("s".repeat(200).into())),
            ]);
            let gql = format!("FOR i IN $ids INSERT (:B{b} {{i: i, p: $p}})");
            let mut st = tx.execute(&gql, p).await.map_err(text)?;
            while st.next().await.map_err(text)?.is_some() {}
        }
        tx.commit().await.map_err(text)?;
        ack.fetch_add(1, Ordering::SeqCst);
    }
    Ok(())
}

/// The value that update `k` of writer `w` stores.
fn value(w: usize, k: i64) -> String {
    format!("{w}:{k};").repeat(VALUE / format!("{w}:{k};").len())
}

/// Large values replaced in place, until the log has been checkpointed and
/// its segments reused more than once.
async fn checkpoint(db: &Database, acks: &Acks) -> Res<()> {
    let s = session(db).await?;
    for w in 0..UPDATERS {
        let gql = format!("INSERT (:C{w} {{v: 0, p: ''}})");
        rows(&s, &gql, Parameters::new()).await.map_err(text)?;
    }
    let acks = acks.clone();
    each(db, UPDATERS, move |w, s| {
        let acks = acks.clone();
        async move {
            let gql = format!("MATCH (c:C{w}) SET c.v = $k, c.p = $p");
            for k in 1..=UPDATES {
                let p = Parameters::from([
                    ("k".to_owned(), Value::Int(k)),
                    ("p".to_owned(), Value::String(value(w, k).into())),
                ]);
                rows(&s, &gql, p).await.map_err(text)?;
                acks[w].fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }
    })
    .await
}

/// Step 1, a fast initial load; step 2, an index built over it; step 3, a
/// commit that maintains the index.
async fn load(db: &Database, ack: &AtomicU64) -> Res<()> {
    let s = session(db).await?;
    let dir = Path::new("/tmp/load");
    std::fs::create_dir_all(dir).map_err(text)?;
    let mut csv = String::from("id:ID,i:long,p:string\n");
    for i in 0..LOADED {
        csv.push_str(&format!("{i},{i},{}\n", "x".repeat(400)));
    }
    std::fs::write(dir.join("nodes.csv"), csv).map_err(text)?;
    let target = ImportTarget::Graph(GRAPH.into());
    let mut r = ImportRequest::new(Format::Csv, target, dir, "nodes.csv", "report");
    r.mode = ImportMode::FastLoad;
    r.nodes = vec![InputFile {
        labels: vec!["L".into()],
        ..InputFile::new("nodes.csv")
    }];
    s.import(r).await.map_err(text)?;
    ack.store(1, Ordering::SeqCst);
    s.create_index(GRAPH, IndexKind::Range, Entity::Node, "L", &["i"])
        .await
        .map_err(text)?;
    ack.store(2, Ordering::SeqCst);
    // The build runs in the background; its writes are part of the log.
    loop {
        let r = rows(&s, "CALL show_indexes()", Parameters::new())
            .await
            .map_err(text)?;
        if !format!("{r:?}").contains("POPULATING") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let ids = (0..ADDED).map(|i| Value::Int(LOADED + i)).collect();
    let p = Parameters::from([("ids".to_owned(), Value::List(ids))]);
    rows(&s, "FOR i IN $ids INSERT (:L {i: i, added: true})", p)
        .await
        .map_err(text)?;
    ack.store(3, Ordering::SeqCst);
    Ok(())
}

/// Step 1, nodes; step 2, a backup of them; step 3, its restoration; then
/// one step per small commit in the source.
async fn backup(db: &Database, mount: &Path, ack: &AtomicU64) -> Res<()> {
    let s = session(db).await?;
    let ids = (0..KEPT).map(Value::Int).collect();
    let p = Parameters::from([("ids".to_owned(), Value::List(ids))]);
    rows(&s, "FOR i IN $ids INSERT (:K {i: i})", p)
        .await
        .map_err(text)?;
    ack.store(1, Ordering::SeqCst);
    let (copy, restored) = (mount.join("copy"), mount.join("restored"));
    std::fs::create_dir(&copy).map_err(text)?;
    db.backup(&copy).await.map_err(text)?;
    ack.store(2, Ordering::SeqCst);
    std::fs::create_dir(&restored).map_err(text)?;
    Database::restore(&copy, &restored, Arc::new(FsStorage), CAP, options())
        .await
        .map_err(text)?
        .close()
        .await
        .map_err(text)?;
    ack.store(3, Ordering::SeqCst);
    for k in 1..=AFTER {
        rows(&s, &format!("INSERT (:A {{k: {k}}})"), Parameters::new())
            .await
            .map_err(text)?;
        ack.fetch_add(1, Ordering::SeqCst);
    }
    Ok(())
}

/// Opens the database a power cut left under `mount` and checks it against
/// `acks`, the steps that had returned before the cut.
pub(crate) fn verify(name: &str, mount: &Path, acks: &str) -> Res<()> {
    let acks: Vec<i64> = acks
        .split(',')
        .map(|a| a.parse().map_err(text))
        .collect::<Res<_>>()?;
    runtime()?.block_on(async {
        let db = open(&mount.join("db")).await?;
        let s = session(&db).await?;
        match name {
            "commits" => verify_commits(&s, &acks).await?,
            "spill" => {
                for b in 1..=LARGE {
                    let q = format!("MATCH (n:B{b}) RETURN COUNT(*) AS c");
                    whole(
                        count(&s, &q).await?,
                        STATEMENTS * PER_STATEMENT,
                        b <= acks[0],
                        &q,
                    )?;
                }
            }
            "checkpoint" => verify_checkpoint(&s, &acks).await?,
            "load" => verify_load(&s, acks[0]).await?,
            "backup" => verify_backup(&s, mount, acks[0]).await?,
            _ => return Err(format!("no workload {name}")),
        }
        sound(&db).await?;
        db.close().await.map_err(text)
    })
}

async fn open(dir: &Path) -> Res<Database> {
    Database::open(dir, Arc::new(FsStorage), CAP, options())
        .await
        .map_err(|e| format!("the open is refused: {e}"))
}

async fn sound(db: &Database) -> Res<()> {
    let r = db.check_integrity().await.map_err(text)?;
    if r.is_ok() {
        return Ok(());
    }
    Err(format!("integrity: {:?}", r.problems))
}

/// `got` rows of a step of `all`: all of them, or none if the step had not
/// returned.
fn whole(got: i64, all: i64, returned: bool, what: &str) -> Res<()> {
    if got == all || (got == 0 && !returned) {
        return Ok(());
    }
    Err(format!("{what}: {got} of {all}, returned: {returned}"))
}

async fn verify_commits(s: &Session, acks: &[i64]) -> Res<()> {
    for (w, &acked) in acks.iter().enumerate() {
        let v = ints(s, &format!("MATCH (c:C{w}) RETURN c.v AS v")).await?;
        let v = match v[..] {
            // The counters are made before the first counted step.
            [] if acked == 0 => 0,
            [ref r] => r[0],
            _ => return Err(format!("writer {w}: {} counters", v.len())),
        };
        if v < acked {
            return Err(format!(
                "writer {w}: commit {acked} returned, {v} is stored"
            ));
        }
        let q = format!("MATCH (r:R{w}) RETURN r.k AS k ORDER BY k");
        let got: Vec<i64> = ints(s, &q).await?.concat();
        let want: Vec<i64> = (1..=v).flat_map(|k| [k; 3]).collect();
        if got != want {
            return Err(format!("writer {w}: the counter is {v}, the nodes {got:?}"));
        }
    }
    Ok(())
}

async fn verify_checkpoint(s: &Session, acks: &[i64]) -> Res<()> {
    for (w, &acked) in acks.iter().enumerate() {
        let q = format!("MATCH (c:C{w}) RETURN c.v AS v, c.p AS p");
        let r = rows(s, &q, Parameters::new()).await.map_err(text)?;
        match r.first().map(Vec::as_slice) {
            None if acked == 0 => {}
            Some([Value::Int(v), Value::String(p)]) if r.len() == 1 => {
                if *v < acked {
                    return Err(format!(
                        "writer {w}: update {acked} returned, {v} is stored"
                    ));
                }
                if **p != *(if *v == 0 { String::new() } else { value(w, *v) }) {
                    return Err(format!("writer {w}: update {v} holds another value"));
                }
            }
            _ => return Err(format!("writer {w}: {} rows", r.len())),
        }
    }
    Ok(())
}

async fn verify_load(s: &Session, acked: i64) -> Res<()> {
    let q = "MATCH (n:L) WHERE n.added IS NULL RETURN COUNT(*) AS c";
    let loaded = count(s, q).await?;
    whole(loaded, LOADED, acked >= 1, "loaded nodes")?;
    let q = "MATCH (n:L) WHERE n.added RETURN COUNT(*) AS c";
    whole(count(s, q).await?, ADDED, acked >= 3, "added nodes")?;
    if loaded > 0 {
        // Through the index when it is online, by a scan otherwise.
        let q = format!("MATCH (n:L {{i: {}}}) RETURN COUNT(*) AS c", LOADED / 2);
        whole(count(s, &q).await?, 1, true, "a node by its key")?;
    }
    let q = "CALL show_indexes()";
    let indexes = rows(s, q, Parameters::new()).await.map_err(text)?;
    if acked >= 2 && !format!("{indexes:?}").contains("RANGE") {
        return Err("the index whose creation returned is missing".into());
    }
    Ok(())
}

async fn verify_backup(s: &Session, mount: &Path, acked: i64) -> Res<()> {
    let kept = "MATCH (n:K) RETURN COUNT(*) AS c";
    whole(count(s, kept).await?, KEPT, acked >= 1, "nodes")?;
    let after = count(s, "MATCH (n:A) RETURN COUNT(*) AS c").await?;
    if after < acked - 3 {
        return Err(format!(
            "{} commits returned, {after} are stored",
            acked - 3
        ));
    }
    // A backup or a restoration cut short may be refused; one that is
    // accepted holds everything.
    let again = mount.join("again");
    std::fs::create_dir(&again).map_err(text)?;
    match Database::restore(
        &mount.join("copy"),
        &again,
        Arc::new(FsStorage),
        CAP,
        options(),
    )
    .await
    {
        Ok(db) => {
            let n = count(&session(&db).await?, kept).await?;
            whole(n, KEPT, true, "nodes of the backup")?;
            sound(&db).await?;
            db.close().await.map_err(text)?;
        }
        Err(e) if acked >= 2 => return Err(format!("the finished backup is refused: {e}")),
        Err(_) => {}
    }
    match open(&mount.join("restored")).await {
        Ok(db) => {
            let n = count(&session(&db).await?, kept).await?;
            whole(n, KEPT, true, "restored nodes")?;
            sound(&db).await?;
            db.close().await.map_err(text)?;
        }
        Err(e) if acked >= 3 => return Err(format!("the finished restoration: {e}")),
        Err(_) => {}
    }
    Ok(())
}
