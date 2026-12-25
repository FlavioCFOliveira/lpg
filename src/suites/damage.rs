//! The damage campaign (TS-30 Data boundaries; rmp #469): seeded damage of
//! every file of a database, of a backup and of a native dump.
//!
//! A sound database is built once per run with generated statements, and
//! its files are kept in memory ([`Image`]). Each case damages a copy,
//! writes it to a new directory, and does all that a user can do with it:
//! open, read every element, ask the indexes and the counts, run the
//! integrity check, write, and open again ([`examine`]).
//!
//! **Oracle** ([`judge`]). Either an error, or exactly a state that the
//! durability rules allow (TS-13):
//!
//! - damage anywhere but in the newest synced group of the WAL gives an
//!   error or the last committed state ([`Rule::Exact`]);
//! - damage in the last groups, with no intact group after them, looks like
//!   a torn end of the log and may lose those groups, no others: a committed
//!   prefix ([`Rule::Prefix`]);
//! - damage under a **valid** checksum, and an older copy of a page, cannot
//!   be refused by the checksum. Then every difference that a read shows
//!   must be reported by the integrity check, except in what has no second
//!   copy: the value of a property that no index covers, or a name
//!   ([`Rule::Reported`]).
//!
//! No case may panic, on any thread, hang, or take unbounded memory.
//!
//! The method is that of SQLite's `test/corrupt*.test` (@ `27b37bc`, public
//! domain): damage each region of a copy, then query it and run
//! `integrity_check`; of Lucene's `TestAllFilesDetectTruncation`,
//! `TestAllFilesDetectMismatchedChecksum` and `TestSwappedIndexFiles` (@
//! `3d903e3`, Apache-2.0): every file, none exempt; and of PostgreSQL's
//! `src/bin/pg_verifybackup/t/003_corruption.pl` (@ `9d8a5ab`) for the
//! backup. They ask for "no crash" or for an error; the allowed states here
//! are those of RocksDB's `db_stress_tool/expected_state.h` (@ `72d4f0b`,
//! Apache-2.0). Studied only, no code copied.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use crate::obs::MetricsSink;
use crate::ops::bulk::{ExportScope, Format, ImportMode, ImportRequest, ImportTarget};
use crate::storage::control::{self, SLOT_SIZE};
use crate::storage::engine::{CONTROL, Engine, LOCK, Tuning, data_name};
use crate::storage::page::{self, PAGE_BYTES, PAGE_SIZE};
use crate::storage::wal::{
    FRAME_BYTES, FRAME_SIZE, KIND_COMMIT, decode_frame, parse_segment_name, segment_name,
};
use crate::sync::Arc;
use crate::test_support::algo::AllowAll;
use crate::test_support::env::NullSink;
use crate::test_support::r#gen::gql::{self, GqlSchema};
use crate::test_support::r#gen::names::quote;
use crate::test_support::model::{DEFAULT_GRAPH_PATH, DbState, GraphModel};
use crate::test_support::{OWNER, TestContext, lpg_test, no_flush};
use crate::types::Value;
use crate::{Database, Entity, IndexKind, Options, Parameters, Session};

/// The memory cap of the damaged databases.
const CAP: u64 = 24 << 20;
/// A case that takes longer hangs. The slowest sound case takes well under
/// a second.
const HANG: Duration = Duration::from_secs(120);
/// The most resident memory a case may add: the cap, the files it reads
/// and the state the test itself holds stay far below it.
const MEMORY: u64 = 400 << 20;
/// The `uid` of the node each case writes after its reads.
const WRITTEN: i64 = 1 << 40;

const SECTOR: u64 = 512;
/// The bytes of one block of an [`Image`].
const BLOCK: u64 = 4096;

fn tuning() -> Tuning {
    Tuning {
        checkpoint_interval: Duration::from_secs(3600),
        checkpoint_commits: u64::MAX,
        ..Tuning::default()
    }
}

fn sink() -> Arc<dyn MetricsSink> {
    Arc::new(NullSink)
}

/// A file in memory: its length and its blocks that are not zero.
#[derive(Clone, Default)]
struct File {
    len: u64,
    blocks: BTreeMap<u64, Arc<Vec<u8>>>,
}

impl File {
    fn of(bytes: &[u8]) -> File {
        let mut f = File {
            len: bytes.len() as u64,
            ..File::default()
        };
        for (i, b) in bytes.chunks(BLOCK as usize).enumerate() {
            if b.iter().any(|&x| x != 0) {
                let mut b = b.to_vec();
                b.resize(BLOCK as usize, 0);
                f.blocks.insert(i as u64, Arc::new(b));
            }
        }
        f
    }

    fn read(&self, at: u64, len: u64) -> Vec<u8> {
        (at..at + len)
            .map(|i| {
                self.blocks
                    .get(&(i / BLOCK))
                    .map_or(0, |b| b[(i % BLOCK) as usize])
            })
            .collect()
    }

    /// Writes `bytes` at `at`, inside the file or past its end.
    fn write(&mut self, at: u64, bytes: &[u8]) {
        for (i, &x) in (at..).zip(bytes) {
            let b = self
                .blocks
                .entry(i / BLOCK)
                .or_insert_with(|| Arc::new(vec![0; BLOCK as usize]));
            if b[(i % BLOCK) as usize] != x {
                Arc::make_mut(b)[(i % BLOCK) as usize] = x;
            }
        }
        self.len = self.len.max(at + bytes.len() as u64);
    }

    fn truncate(&mut self, len: u64) {
        if len < self.len {
            let end = self.len.div_ceil(BLOCK) * BLOCK;
            let cut = end.min(len.div_ceil(BLOCK) * BLOCK);
            self.write(len, &vec![0; (cut - len) as usize]);
            self.blocks.split_off(&len.div_ceil(BLOCK));
        }
        self.len = len;
    }

    fn save(&self, path: &Path) {
        use std::os::unix::fs::FileExt as _;
        let f = std::fs::File::create(path).expect("create a file of the image");
        for (i, b) in &self.blocks {
            f.write_all_at(b, i * BLOCK).expect("write a block");
        }
        f.set_len(self.len).expect("set the length");
    }

    /// Whether the bytes in `at..at + len` are the same in both.
    fn same(&self, o: &File, at: u64, len: u64) -> bool {
        (at / BLOCK..(at + len).div_ceil(BLOCK)).all(|b| {
            match (self.blocks.get(&b), o.blocks.get(&b)) {
                (Some(x), Some(y)) if Arc::ptr_eq(x, y) => true,
                (None, None) => true,
                _ => {
                    let (s, e) = (at.max(b * BLOCK), (at + len).min((b + 1) * BLOCK));
                    self.read(s, e - s) == o.read(s, e - s)
                }
            }
        })
    }

    fn equal(&self, o: &File) -> bool {
        self.len == o.len && self.same(o, 0, self.len)
    }
}

/// The files of a directory, in memory.
#[derive(Clone, Default)]
struct Image {
    files: BTreeMap<String, File>,
}

impl Image {
    /// The files directly in `dir`, `LOCK` left out.
    fn of(dir: &Path) -> Image {
        let mut files = BTreeMap::new();
        for e in std::fs::read_dir(dir).expect("list the directory") {
            let e = e.expect("a directory entry");
            let name = e.file_name().into_string().expect("a UTF-8 name");
            if name != LOCK && e.file_type().expect("a file type").is_file() {
                let bytes = std::fs::read(e.path()).expect("read a file");
                files.insert(name, File::of(&bytes));
            }
        }
        Image { files }
    }

    fn save(&self, dir: &Path) {
        for (name, f) in &self.files {
            f.save(&dir.join(name));
        }
    }

    /// The files of a database, with its `LOCK`, which holds nothing.
    fn save_database(&self, dir: &Path) {
        self.save(dir);
        std::fs::File::create(dir.join(LOCK)).expect("create LOCK");
    }

    /// The names of its WAL segments, oldest first.
    fn segments(&self) -> Vec<String> {
        let mut s: Vec<(u64, String)> = self
            .files
            .keys()
            .filter_map(|n| Some((parse_segment_name(n.as_ref())?.1, n.clone())))
            .collect();
        s.sort();
        s.into_iter().map(|(_, n)| n).collect()
    }

    /// The end of the last valid frame of segment `name`, as an offset in
    /// it, and the start of the group that ends there.
    fn log_end(&self, name: &str) -> (u64, u64) {
        let first = parse_segment_name(name.as_ref()).expect("a segment").1;
        let f = &self.files[name];
        let (mut at, mut group) = (0, 0);
        while at + FRAME_BYTES <= f.len {
            let Some(h) = decode_frame(&f.read(at, FRAME_SIZE as u64), first + at) else {
                break;
            };
            group = h.first_lsn.saturating_sub(first);
            at += FRAME_BYTES;
        }
        (at, group)
    }

    /// The last groups of the log, counted back from its end, that `now`
    /// holds with another byte. No valid group follows them, so recovery
    /// cannot tell them from a torn tail and may discard them (TS-13,
    /// Damage in the newest group); damage before them is corruption.
    fn damaged_tail(&self, now: &Image) -> usize {
        // Each group: whether it holds another byte.
        let mut groups: Vec<bool> = Vec::new();
        let mut damaged = false;
        for name in self.segments() {
            let first = parse_segment_name(name.as_ref()).expect("a segment").1;
            let f = &self.files[&name];
            let mut at = 0;
            while at + FRAME_BYTES <= f.len {
                let b = f.read(at, FRAME_BYTES);
                let Some(h) = decode_frame(&b[..FRAME_SIZE], first + at) else {
                    break;
                };
                let same = now
                    .files
                    .get(&name)
                    .is_some_and(|n| n.len >= at + FRAME_BYTES && n.read(at, FRAME_BYTES) == b);
                damaged |= !same;
                // Its commit frame ends a group.
                if h.kind == KIND_COMMIT {
                    groups.push(std::mem::take(&mut damaged));
                }
                at += FRAME_BYTES;
            }
        }
        groups.iter().rev().take_while(|d| **d).count()
    }
}

/// A database of the campaign: its files at one moment, and the state after
/// each of its commits up to it.
#[derive(Clone)]
struct Moment {
    image: Image,
    /// Every committed state, oldest first; the last is the one it holds.
    states: Vec<DbState>,
    pages: u64,
}

/// The databases of a run: two moments of one, closed and not, and another.
struct World {
    /// Not closed, at an earlier moment, with commits in its WAL.
    early: Moment,
    /// Not closed, later, after one more checkpoint, with commits in its
    /// WAL.
    late: Moment,
    /// `early` and `late`, closed cleanly.
    early_closed: Moment,
    late_closed: Moment,
    /// Another database, closed cleanly.
    other: Moment,
    /// A backup of `late`, one of `early`, and one of `other`.
    backup: Image,
    early_backup: Image,
    other_backup: Image,
    /// A native dump of `late`.
    dump: File,
    /// The labels, edge types and keys of `late`.
    schema: GqlSchema,
}

async fn session(db: &Database) -> Session {
    db.session(OWNER, None, None).await.expect("a session")
}

async fn rows(s: &Session, gql: &str, p: Parameters) -> Result<Vec<Vec<Value>>, crate::Error> {
    let mut st = s.execute(gql, p).await?;
    let mut out = Vec::new();
    while let Some(r) = st.next().await? {
        out.push(r);
    }
    Ok(out)
}

fn state(db: &Database) -> Result<DbState, String> {
    DbState::read(&db.engine_handle())
}

/// The engine at `dir` as a database.
fn open(dir: &Path) -> Result<Database, String> {
    Engine::open_tuned(dir, no_flush(), CAP, sink(), tuning())
        .map(|e| Database::wrap(e, Options::new(Arc::new(AllowAll))))
        .map_err(|e| e.to_string())
}

/// `n` generated statements, each its own commit, checked against `model`;
/// the state after each is added to `states`.
async fn work(
    db: &Database,
    rng: &mut ChaCha8Rng,
    schema: &mut GqlSchema,
    model: &mut GraphModel,
    states: &mut Vec<DbState>,
    n: usize,
) {
    let s = session(db).await;
    let mut done = 0;
    while done < n {
        let st = gql::statement(rng, schema);
        if matches!(st.effect, gql::Effect::Read(_) | gql::Effect::Error { .. }) {
            continue;
        }
        let refused = model.refusal(DEFAULT_GRAPH_PATH, &st.effect);
        let got = rows(&s, &st.text, st.params.clone()).await;
        match (refused, got) {
            (None, Ok(_)) => model.apply(DEFAULT_GRAPH_PATH, &st.effect),
            (Some(code), Err(e)) if e.code() == code => continue,
            (want, got) => panic!("{}: expected {want:?}, got {got:?}", st.text),
        }
        let now = state(db).expect("read the state");
        // The state is checked against the model once, so that what the
        // cases compare with is not lpg's own output.
        let mut seen = now.model().expect("the state has a model");
        seen.schema.clone_from(&model.schema);
        assert_eq!(model.diff(&seen), None, "{}", st.text);
        // A statement that changes nothing is no commit.
        if states.last().is_none_or(|s| s.diff(&now).is_some()) {
            states.push(now);
        }
        done += 1;
    }
}

fn moment(db: &Database, states: &[DbState]) -> Moment {
    let e = db.engine_handle();
    Moment {
        image: Image::of(&db.inner.location),
        states: states.to_vec(),
        pages: e.data().page_count(),
    }
}

/// `m`, opened and closed cleanly.
fn closed(ctx: &mut TestContext, m: &Moment) -> Moment {
    let dir = scratch(ctx);
    m.image.save_database(dir.path());
    let e = Engine::open_tuned(dir.path(), no_flush(), CAP, sink(), tuning()).expect("open");
    e.close().expect("close");
    let e = Engine::open_tuned(dir.path(), no_flush(), CAP, sink(), tuning()).expect("open");
    let pages = e.data().page_count();
    e.close().expect("close");
    Moment {
        image: Image::of(dir.path()),
        states: m.states.clone(),
        pages,
    }
}

/// The directory of a case: in the lab directory on ext4 when it is set,
/// else in `GRAPH_DIR`.
fn scratch(_: &mut TestContext) -> tempfile::TempDir {
    let (dirs, _) = super::suite_dirs();
    tempfile::tempdir_in(&dirs[0].1).expect("a directory for a case")
}

async fn build(ctx: &mut TestContext, commits: usize) -> World {
    let rng = &mut ctx.stream("damage-work");
    let dir = scratch(ctx);
    let create = |dir: &Path| {
        let e = Engine::create_tuned(dir, no_flush(), CAP, OWNER, sink(), tuning());
        let e = e.expect("create a database");
        crate::tx::tests::pause_gc(&e);
        Database::wrap(e, Options::new(Arc::new(AllowAll)))
    };
    let db = create(dir.path());
    let mut schema = GqlSchema::random(rng);
    let (mut model, mut states) = (GraphModel::new(), Vec::new());
    index(&db, &schema).await;
    // Enough nodes and long values for inner pages and overflow chains.
    fill(&db, rng, &mut schema, &mut model, &mut states).await;
    work(&db, rng, &mut schema, &mut model, &mut states, commits).await;
    let e = db.engine_handle();
    e.checkpoint().expect("checkpoint");
    work(&db, rng, &mut schema, &mut model, &mut states, commits / 2).await;
    let early = moment(&db, &states);
    let early_backup = scratch(ctx);
    db.backup(early_backup.path()).await.expect("backup");
    e.checkpoint().expect("checkpoint");
    work(&db, rng, &mut schema, &mut model, &mut states, commits).await;
    e.checkpoint().expect("checkpoint");
    work(
        &db,
        rng,
        &mut schema,
        &mut model,
        &mut states,
        commits / 2 + 2,
    )
    .await;
    let late = moment(&db, &states);
    let backup = scratch(ctx);
    db.backup(backup.path()).await.expect("backup");
    let s = session(&db).await;
    let files = scratch(ctx);
    s.export(
        ExportScope::Database,
        Format::Dump,
        files.path(),
        &["d.dump"],
    )
    .await
    .expect("dump");
    let dump = File::of(&std::fs::read(files.path().join("d.dump")).expect("read the dump"));
    drop((s, e));
    db.close().await.expect("close");

    let other_dir = scratch(ctx);
    let db = create(other_dir.path());
    let mut schema2 = GqlSchema::random(rng);
    let (mut model, mut states) = (GraphModel::new(), Vec::new());
    index(&db, &schema2).await;
    fill(&db, rng, &mut schema2, &mut model, &mut states).await;
    work(&db, rng, &mut schema2, &mut model, &mut states, commits).await;
    let other = closed(ctx, &moment(&db, &states));
    let other_backup = scratch(ctx);
    db.backup(other_backup.path()).await.expect("backup");
    db.close().await.expect("close");
    World {
        early_closed: closed(ctx, &early),
        late_closed: closed(ctx, &late),
        other,
        early,
        late,
        backup: Image::of(backup.path()),
        early_backup: Image::of(early_backup.path()),
        other_backup: Image::of(other_backup.path()),
        dump,
        schema,
    }
}

/// A range index on `uid` and one on another key, both ONLINE.
async fn index(db: &Database, schema: &GqlSchema) {
    let s = session(db).await;
    for key in ["uid", &schema.keys[0]] {
        s.create_index(
            DEFAULT_GRAPH_PATH,
            IndexKind::Range,
            Entity::Node,
            &schema.labels[0],
            &[key],
        )
        .await
        .expect("an index");
    }
    let e = db.engine_handle();
    crate::test_support::wait_until("the indexes are ONLINE", || {
        e.core()
            .catalog
            .schema()
            .values()
            .all(|d| d.state == crate::index::State::Online)
    });
}

/// One commit of 300 nodes in a ring, some with a value that fills an
/// overflow chain.
async fn fill(
    db: &Database,
    rng: &mut ChaCha8Rng,
    schema: &mut GqlSchema,
    model: &mut GraphModel,
    states: &mut Vec<DbState>,
) {
    const N: usize = 300;
    let s = session(db).await;
    let (label, ty) = (schema.labels[0].clone(), schema.edge_types[0].clone());
    let key = schema.keys[1].clone();
    let first = schema.next_uid;
    schema.next_uid += N as i64;
    let mut items = Vec::new();
    let mut nodes = Vec::new();
    for i in 0..N {
        let len = if i % 40 == 7 {
            9_000
        } else {
            rng.random_range(0..200)
        };
        let text: String = (0..len)
            .map(|_| char::from(rng.random_range(b'a'..=b'z')))
            .collect();
        let uid = Value::Int(first + i as i64);
        items.push(Value::Record(
            vec![
                ("u".into(), uid.clone()),
                ("t".into(), Value::string(&text)),
            ]
            .into(),
        ));
        nodes.push(gql::NewNode {
            labels: vec![label.clone()],
            props: vec![("uid".to_owned(), uid), (key.clone(), Value::string(&text))],
        });
    }
    let (l, k, t) = (quote(&label), quote(&key), quote(&ty));
    let p = Parameters::from([("rows".to_owned(), Value::List(items.into()))]);
    let insert = format!("FOR r IN $rows INSERT (:{l} {{uid: r.u, {k}: r.t}})");
    rows(&s, &insert, p).await.expect("insert the nodes");
    model.apply(DEFAULT_GRAPH_PATH, &gql::Effect::InsertNodes(nodes));
    let ring = format!("MATCH (a:{l}), (b:{l}) WHERE b.uid = a.uid + 1 INSERT (a)-[:{t}]->(b)");
    rows(&s, &ring, Parameters::new())
        .await
        .expect("insert the edges");
    let g = model.graphs.get_mut(DEFAULT_GRAPH_PATH).expect("the graph");
    for i in 0..N as i64 - 1 {
        g.edges.push(crate::test_support::model::ModelEdge {
            src: first + i,
            ty: ty.clone(),
            props: BTreeMap::new(),
            dst: first + i + 1,
        });
    }
    let now = state(db).expect("read the state");
    states.push(now);
}

/// A question to the indexes and counters, with the answer that `state`
/// gives: the `uid`s, or the count, sorted.
struct Question {
    gql: String,
    params: Parameters,
    want: Vec<Vec<i64>>,
}

/// Questions about the default graph that use a lookup index, a range
/// index, the adjacency trees and the counters.
fn questions(state: &DbState, schema: &GqlSchema) -> Vec<Question> {
    let mut out = Vec::new();
    let Some((nodes, edges)) = state.graphs.get(DEFAULT_GRAPH_PATH) else {
        return out;
    };
    let uid = |props: &[(String, Value)]| match props.iter().find(|p| p.0 == "uid") {
        Some((_, Value::Int(u))) => Some(*u),
        _ => None,
    };
    let of: BTreeMap<u64, i64> = nodes
        .iter()
        .filter_map(|n| Some((n.0, uid(&n.2)?)))
        .collect();
    // Without a `uid` for each node, or with an edge to no node, the
    // questions have no answer to compare with.
    if of.len() != nodes.len()
        || edges
            .iter()
            .any(|e| !of.contains_key(&e.1) || !of.contains_key(&e.2))
    {
        return out;
    }
    let mut ask = |gql: String, params: Vec<(&str, Value)>, mut want: Vec<Vec<i64>>| {
        want.sort();
        out.push(Question {
            gql,
            params: params.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
            want,
        });
    };
    let count = |n: usize| vec![vec![n as i64]];
    ask(
        "MATCH (n) RETURN COUNT(*) AS c".into(),
        vec![],
        count(nodes.len()),
    );
    ask(
        "MATCH ()-[e]->() RETURN COUNT(*) AS c".into(),
        vec![],
        count(edges.len()),
    );
    for l in &schema.labels {
        let q = quote(l);
        let with: Vec<Vec<i64>> = nodes
            .iter()
            .filter(|n| n.1.contains(l))
            .map(|n| vec![of[&n.0]])
            .collect();
        ask(
            format!("MATCH (n:{q}) RETURN COUNT(*) AS c"),
            vec![],
            count(with.len()),
        );
        ask(format!("MATCH (n:{q}) RETURN n.uid AS u"), vec![], with);
    }
    for t in &schema.edge_types {
        let q = quote(t);
        let ends: Vec<Vec<i64>> = edges
            .iter()
            .filter(|e| e.3 == *t)
            .map(|e| vec![of[&e.1], of[&e.2]])
            .collect();
        ask(
            format!("MATCH ()-[e:{q}]->() RETURN COUNT(*) AS c"),
            vec![],
            count(ends.len()),
        );
        ask(
            format!("MATCH (b)<-[e:{q}]-(a) RETURN a.uid AS a, b.uid AS b"),
            vec![],
            ends,
        );
    }
    let l = &schema.labels[0];
    let q = quote(l);
    let labelled: Vec<_> = nodes.iter().filter(|n| n.1.contains(l)).collect();
    let step = (labelled.len() / 6).max(1);
    for n in labelled.iter().step_by(step) {
        let u = of[&n.0];
        ask(
            format!("MATCH (n:{q}) WHERE n.uid = $u RETURN n.uid AS u"),
            vec![("u", Value::Int(u))],
            vec![vec![u]],
        );
        ask(
            format!("MATCH (n:{q}) WHERE n.uid >= $u AND n.uid < $v RETURN n.uid AS u"),
            vec![("u", Value::Int(u)), ("v", Value::Int(u + 40))],
            labelled
                .iter()
                .map(|m| of[&m.0])
                .filter(|m| (u..u + 40).contains(m))
                .map(|m| vec![m])
                .collect(),
        );
        // Both directions from one node.
        for (gql, a, b) in [
            (
                "MATCH (n:L)-[e]->(m) WHERE n.uid = $u RETURN m.uid AS u",
                1,
                2,
            ),
            (
                "MATCH (n:L)<-[e]-(m) WHERE n.uid = $u RETURN m.uid AS u",
                2,
                1,
            ),
        ] {
            let ends = |e: &crate::test_support::model::EdgeRow, w| if w == 1 { e.1 } else { e.2 };
            ask(
                gql.replacen(":L", &format!(":{q}"), 1),
                vec![("u", Value::Int(u))],
                edges
                    .iter()
                    .filter(|e| ends(e, a) == n.0)
                    .map(|e| vec![of[&ends(e, b)]])
                    .collect(),
            );
        }
    }
    // The second index, for values that only a value of their own type
    // equals.
    let k = &schema.keys[0];
    let value = |n: &&crate::test_support::model::NodeRow| {
        n.2.iter()
            .find(|p| p.0 == *k)
            .map(|p| p.1.clone())
            .filter(|v| {
                matches!(
                    v,
                    Value::String(_) | Value::Bytes(_) | Value::Bool(_) | Value::Date(_)
                )
            })
    };
    let mut seen: Vec<Value> = labelled.iter().filter_map(value).collect();
    seen.dedup();
    seen.truncate(6);
    for v in seen {
        ask(
            format!("MATCH (n:{q}) WHERE n.{} = $v RETURN n.uid AS u", quote(k)),
            vec![("v", v.clone())],
            labelled
                .iter()
                .filter(|n| value(n).as_ref() == Some(&v))
                .map(|n| vec![of[&n.0]])
                .collect(),
        );
    }
    out
}

/// What a case showed.
#[derive(Default)]
struct Seen {
    /// Why it was refused before any read.
    refused: Option<String>,
    state: Option<Result<DbState, String>>,
    /// The questions whose answer differs from what `state` holds.
    wrong: Vec<String>,
    /// Whether a question failed.
    failed: bool,
    check: Option<Result<Vec<String>, String>>,
    /// What went wrong after a write that succeeded.
    after: Option<String>,
}

impl Seen {
    fn refused(why: impl std::fmt::Display) -> Seen {
        Seen {
            refused: Some(why.to_string()),
            ..Seen::default()
        }
    }

    /// Whether some operation of the case failed.
    fn error(&self) -> bool {
        self.refused.is_some()
            || self.failed
            || matches!(self.state, Some(Err(_)))
            || matches!(&self.check, Some(Err(_)))
    }

    /// Whether the integrity check reported a problem, or failed.
    fn reported(&self) -> bool {
        !matches!(&self.check, Some(Ok(p)) if p.is_empty())
    }
}

/// Reads all of `db`, checks it, writes to it, and opens it again.
async fn examine(db: Database, schema: &GqlSchema, reopen: bool) -> Seen {
    let mut out = Seen::default();
    let dir = db.inner.location.clone();
    let before = state(&db);
    let s = db.session(OWNER, None, None).await;
    if let (Ok(s), Ok(st)) = (&s, &before) {
        for q in questions(st, schema) {
            match rows(s, &q.gql, q.params.clone()).await {
                Err(_) => out.failed = true,
                Ok(r) => {
                    let mut got: Vec<Vec<i64>> = r
                        .iter()
                        .map(|r| {
                            r.iter()
                                .map(|v| if let Value::Int(i) = v { *i } else { i64::MIN })
                                .collect()
                        })
                        .collect();
                    got.sort();
                    if got != q.want {
                        out.wrong.push(format!(
                            "{} {:?}: {got:?}, the rows hold {:?}",
                            q.gql, q.params, q.want
                        ));
                    }
                }
            }
        }
    }
    out.check = Some(match db.check_integrity().await {
        Ok(r) => Ok(r.problems.clone()),
        Err(e) => Err(e.to_string()),
    });
    if let (Ok(s), Ok(st)) = (&s, &before) {
        let gql = format!("INSERT (:{} {{uid: {WRITTEN}}})", quote(&schema.labels[0]));
        if rows(s, &gql, Parameters::new()).await.is_ok() {
            out.after = after_write(st, &state(&db)).err();
            if reopen && out.after.is_none() {
                drop((s, db));
                if let Ok(db) = open(&dir) {
                    out.after = after_write(st, &state(&db))
                        .err()
                        .map(|e| format!("opened again: {e}"));
                }
            }
        }
    }
    out.state = Some(before);
    out
}

/// Whether `now` is `before` with the node [`WRITTEN`]; a read that fails
/// is an error, which is allowed.
fn after_write(before: &DbState, now: &Result<DbState, String>) -> Result<(), String> {
    let Ok(now) = now else { return Ok(()) };
    let mut now = now.clone();
    let written = |n: &crate::test_support::model::NodeRow| matches!(&n.2[..], [(k, Value::Int(WRITTEN))] if k == "uid");
    // Damage may have changed a name in the path of the default graph; the
    // graph is then the one that got the node.
    let path = if before.graphs.contains_key(DEFAULT_GRAPH_PATH) {
        Some(DEFAULT_GRAPH_PATH.to_owned())
    } else {
        let mut all = now.graphs.iter();
        all.find(|(_, g)| g.0.iter().any(written))
            .map(|(p, _)| p.clone())
    };
    let nodes = &mut path
        .and_then(|p| now.graphs.get_mut(&p))
        .ok_or("the default graph is gone")?
        .0;
    let n = nodes.len();
    nodes.retain(|n| !written(n));
    if nodes.len() + 1 != n {
        return Err(format!("{} written nodes", n - nodes.len()));
    }
    before.diff(&now).map_or(Ok(()), Err)
}

/// What a case may show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// An error, or the last state.
    Exact,
    /// An error, or one of the last states: at most this many are lost.
    Prefix(usize),
    /// An error, or the integrity check reports what the reads show.
    Reported,
    /// The open is refused.
    Refused,
}

/// How a case ended, for the counts of the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum End {
    Refused,
    ReadFailed,
    Reported,
    Same,
    Prefix,
    /// A difference without a second copy ([`payload_only`]).
    Payload,
}

/// Whether `b` differs from `a` only in what has no second copy: owners,
/// property keys and values.
fn payload_only(a: &DbState, b: &DbState) -> bool {
    let ids = |s: &DbState| -> Vec<(u64, u64, String, crate::catalog::Kind)> {
        let of = s.objects.iter();
        of.map(|o| (o.0, o.1, o.2.clone(), o.3)).collect()
    };
    let defs = |s: &DbState| -> Vec<_> {
        s.schema
            .iter()
            .map(|d| {
                (
                    d.id,
                    d.kind.clone(),
                    d.entity,
                    d.link,
                    d.label.clone(),
                    d.props.clone(),
                )
            })
            .collect()
    };
    type Shape = Vec<(
        String,
        Vec<(u64, Vec<String>)>,
        Vec<(u64, u64, u64, String)>,
    )>;
    let shape = |s: &DbState| -> Shape {
        s.graphs
            .iter()
            .map(|(path, (n, e))| {
                (
                    path.clone(),
                    n.iter().map(|n| (n.0, n.1.clone())).collect(),
                    e.iter().map(|e| (e.0, e.1, e.2, e.3.clone())).collect(),
                )
            })
            .collect()
    };
    ids(a) == ids(b) && defs(a) == defs(b) && shape(a) == shape(b)
}

/// Decides whether `seen` is allowed for a database that holds `states`.
fn judge(rule: Rule, states: &[DbState], seen: &Seen, by_model: bool) -> Result<End, String> {
    if seen.refused.is_some() {
        return Ok(End::Refused);
    }
    if rule == Rule::Refused {
        return Err("it is not refused".to_owned());
    }
    let Some(Ok(got)) = &seen.state else {
        return Ok(End::ReadFailed);
    };
    let last = states.len() - 1;
    let differs = |want: &DbState| {
        if by_model {
            // Identifiers are new after an import.
            return match (want.model(), got.model()) {
                (Ok(mut a), Ok(b)) => {
                    a.schema.clone_from(&b.schema);
                    a.diff(&b)
                }
                (a, b) => Some(format!("no model: {:?} {:?}", a.err(), b.err())),
            };
        }
        want.diff(got)
    };
    let found = (0..=last).rev().find(|&i| differs(&states[i]).is_none());
    let lost = match rule {
        Rule::Prefix(n) => n,
        Rule::Exact | Rule::Reported | Rule::Refused => 0,
    };
    if let Some(i) = found
        && last - i <= lost
    {
        if !seen.wrong.is_empty() && !seen.reported() {
            return Err(format!("the rows are right, but {}", seen.wrong.join("; ")));
        }
        if rule != Rule::Reported && !seen.wrong.is_empty() {
            return Err(format!("wrong without an error: {}", seen.wrong.join("; ")));
        }
        if let Some(e) = &seen.after
            && !seen.reported()
        {
            return Err(format!("after a write: {e}"));
        }
        return Ok(match (seen.reported(), i == last) {
            (true, _) => End::Reported,
            (false, true) if seen.error() => End::ReadFailed,
            (false, true) => End::Same,
            (false, false) => End::Prefix,
        });
    }
    let diff = differs(&states[last]).unwrap_or_default();
    let diff: String = diff.chars().take(600).collect();
    let older = found.map_or(String::new(), |i| {
        format!(" (the state {} commits before the last)", last - i)
    });
    if rule != Rule::Reported {
        return Err(format!(
            "other data without an error{older}: {diff}; the check: {:?}",
            seen.check
        ));
    }
    if seen.reported() {
        return Ok(End::Reported);
    }
    if !payload_only(&states[last], got) {
        return Err(format!("the check misses{older}: {diff}"));
    }
    if !seen.wrong.is_empty() {
        return Err(format!("the check misses: {}", seen.wrong.join("; ")));
    }
    if let Some(e) = &seen.after {
        return Err(format!("the check misses; after a write: {e}"));
    }
    Ok(End::Payload)
}

/// Runs `f` on its own thread and gives its result, or why it is wrong
/// whatever it returned: a panic of any thread, a hang, too much memory.
fn guarded<T: Send + 'static>(
    alone: bool,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    use std::sync::{Mutex, Once, PoisonError};
    static PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let next = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |i| {
            PANICS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(i.to_string());
            next(i);
        }));
    });
    let status = |key: &str| -> u64 {
        let s = std::fs::read_to_string("/proc/self/status").expect("the process status");
        let l = s
            .lines()
            .find(|l| l.starts_with(key))
            .expect("a line of it");
        let kib: u64 = l
            .split_whitespace()
            .nth(1)
            .and_then(|n| n.parse().ok())
            .expect("KiB");
        kib << 10
    };
    // Makes the peak the current size (proc(5), clear_refs).
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    let start = status("VmRSS");
    PANICS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::Builder::new()
        .name("damage-case".to_owned())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .expect("start the thread of a case");
    let r = rx.recv_timeout(HANG);
    if matches!(r, Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
        return Err(format!("it does not end within {HANG:?}"));
    }
    let joined = t.join();
    let panics = std::mem::take(&mut *PANICS.lock().unwrap_or_else(PoisonError::into_inner));
    let peak = status("VmHWM");
    match r {
        // The other tests of this process panic on purpose.
        Ok(_) if alone && !panics.is_empty() => Err(format!("a panic: {}", panics.join("; "))),
        Ok(_) if alone && peak > start + MEMORY => {
            Err(format!("{} MiB of memory", (peak - start) >> 20))
        }
        Ok(v) => Ok(v),
        Err(_) => Err(format!(
            "it panics: {:?} {}",
            joined.is_err(),
            panics.join("; ")
        )),
    }
}

/// How the files of a case are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Open,
    Restore,
    Import(ImportMode),
}

/// One case: the damaged files, and what they may show.
struct Case {
    what: String,
    image: Image,
    way: Way,
    rule: Rule,
    /// Every changed byte lies in pages that a check reads, under a
    /// checksum that no longer holds: the check must report it when no
    /// read fails.
    must_report: bool,
}

/// Runs `case` in `dir`.
fn run_case(
    dir: PathBuf,
    case: &Case,
    schema: GqlSchema,
    reopen: bool,
) -> impl FnOnce() -> Seen + use<> {
    let (image, way) = (case.image.clone(), case.way);
    move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime");
        rt.block_on(async {
            let src = dir.join("files");
            std::fs::create_dir(&src).expect("a directory");
            if way == Way::Open {
                image.save_database(&src);
            } else {
                image.save(&src);
            }
            let to = dir.join("to");
            std::fs::create_dir(&to).expect("a directory");
            let db = match way {
                Way::Open => open(&src),
                Way::Restore => crate::ops::restore::restore(&src, &to, no_flush(), CAP, sink())
                    .map(|e| Database::wrap(e, Options::new(Arc::new(AllowAll))))
                    .map_err(|e| e.to_string()),
                Way::Import(mode) => import(&src, &to, mode).await,
            };
            match db {
                Ok(db) => examine(db, &schema, reopen && way == Way::Open).await,
                Err(e) => Seen::refused(e),
            }
        })
    }
}

/// Imports the dump in `src` into a new database in `to`. After a refusal
/// the database must hold no node.
async fn import(src: &Path, to: &Path, mode: ImportMode) -> Result<Database, String> {
    let e = Engine::create_tuned(to, no_flush(), CAP, OWNER, sink(), tuning());
    let db = Database::wrap(e.expect("create"), Options::new(Arc::new(AllowAll)));
    let mut req = ImportRequest::new(
        Format::Dump,
        ImportTarget::Database,
        src,
        "d.dump",
        "report",
    );
    req.mode = mode;
    let r = session(&db).await.import(req).await;
    match r {
        Ok(_) => Ok(db),
        Err(e) => {
            let left = state(&db).expect("a refused import leaves a sound database");
            let n: usize = left.graphs.values().map(|g| g.0.len() + g.1.len()).sum();
            assert_eq!(n, 0, "a refused import left {n} elements: {e}");
            Err(e.to_string())
        }
    }
}

/// Damages `f` somewhere in `from..to`, in a way drawn from `rng`, and
/// names it. `stale` is an older copy of the same file, `foreign` the same
/// file of another database.
fn hurt(
    rng: &mut ChaCha8Rng,
    f: &mut File,
    (from, to): (u64, u64),
    stale: Option<&File>,
    foreign: Option<&File>,
) -> String {
    let before = f.clone();
    if to.min(f.len) <= from {
        return resize(rng, f, before.len);
    }
    loop {
        let unit = [SECTOR, BLOCK, PAGE_BYTES][rng.random_range(0..3)];
        let span = (to - from).max(1);
        let at = from + rng.random_range(0..span);
        let block = at / unit * unit;
        let what = match rng.random_range(0..9) {
            0..=2 => {
                let n = rng.random_range(1..=3);
                let mut s = format!("{n} flipped bits:");
                for _ in 0..n {
                    let at = from + rng.random_range(0..span);
                    let bit = 1u8 << rng.random_range(0..8);
                    let b = f.read(at, 1)[0];
                    f.write(at, &[b ^ bit]);
                    s.push_str(&format!(" {at}^{bit:#x}"));
                }
                s
            }
            3 => {
                f.write(block, &vec![0; unit as usize]);
                format!("{unit} zero bytes at {block}")
            }
            4 | 5 => {
                let other = (from + rng.random_range(0..span)) / unit * unit;
                let (a, b) = (f.read(block, unit), f.read(other, unit));
                if rng.random() {
                    f.write(block, &b);
                    f.write(other, &a);
                    format!("the {unit} bytes at {block} and at {other} swapped")
                } else {
                    f.write(block, &b);
                    format!("the {unit} bytes at {other} copied to {block}")
                }
            }
            6 => {
                let Some(s) = stale else { continue };
                f.write(block, &s.read(block, unit));
                format!("an older copy of the {unit} bytes at {block}")
            }
            7 => {
                let Some(s) = foreign else { continue };
                f.write(block, &s.read(block, unit));
                format!("the {unit} bytes at {block} of another database")
            }
            _ => {
                let junk: Vec<u8> = (0..unit).map(|_| rng.random()).collect();
                f.write(block, &junk);
                format!("{unit} random bytes at {block}")
            }
        };
        // Damage that changes nothing proves nothing.
        f.truncate(before.len);
        if !f.equal(&before) {
            return what;
        }
    }
}

/// Changes the length of `f`, whose content ends at `end`.
fn resize(rng: &mut ChaCha8Rng, f: &mut File, end: u64) -> String {
    let old = f.len;
    while f.len == old {
        match rng.random_range(0..7) {
            0 => f.truncate(old.saturating_sub(1)),
            1 => f.truncate(old + 1),
            2 => f.truncate(0),
            3 => f.truncate(rng.random_range(0..end.max(1))),
            4 => f.truncate(rng.random_range(0..end.max(1)) / PAGE_BYTES * PAGE_BYTES),
            5 => {
                let junk: Vec<u8> = (0..SECTOR).map(|_| rng.random()).collect();
                f.write(old, &junk);
            }
            _ => f.truncate(old + PAGE_BYTES),
        }
    }
    format!("{old} bytes long, made {}", f.len)
}

/// Whether the checksum of `page` holds at page number `p`, computed here
/// from TS-12 (Page number binding) and not by the engine, so that a page
/// that the engine wrongly accepts is not excused.
fn checksum_holds(page: &[u8], p: u64) -> bool {
    let crc = crc32c::crc32c_append(crc32c::crc32c(&p.to_le_bytes()), &page[4..]);
    page[..4] == crc.to_le_bytes()
}

/// A case with damage that the checksums must stop.
fn detected(rng: &mut ChaCha8Rng, w: &World) -> Case {
    let clean = rng.random_bool(0.5);
    let (m, old) = if clean {
        (&w.late_closed, &w.early_closed)
    } else {
        (&w.late, &w.early)
    };
    let mut image = m.image.clone();
    let which = rng.random_range(0..10);
    let data = data_name(1);
    let (what, rule, must_report) = if which < 5 {
        let f = image.files.get_mut(&data).expect("the data file");
        let end = m.pages * PAGE_BYTES;
        if which == 0 {
            (resize(rng, f, end), Rule::Exact, false)
        } else {
            // An older page of the same position keeps a valid checksum.
            let foreign = w.other.image.files.get(&data);
            let what = hurt(rng, f, (0, end), None, foreign);
            let f = &image.files[&data];
            let pages = (0..m.pages).filter(|p| {
                let (at, was) = (p * PAGE_BYTES, &m.image.files[&data]);
                !f.same(was, at, PAGE_BYTES)
            });
            // A page of the other database, or a copy of it, may be valid
            // here.
            let mut all = pages.map(|p| checksum_holds(&f.read(p * PAGE_BYTES, PAGE_BYTES), p));
            let (mut any, mut valid) = (false, false);
            for ok in &mut all {
                any = true;
                valid |= ok;
            }
            let rule = if valid { Rule::Reported } else { Rule::Exact };
            (what, rule, any && !valid && clean)
        }
    } else if which < 8 {
        let segs = image.segments();
        let name = segs[rng.random_range(0..segs.len())].clone();
        let (end, group) = m.image.log_end(&name);
        let f = image.files.get_mut(&name).expect("the segment");
        if rng.random_bool(0.2) {
            (
                format!("{name}: {}", resize(rng, f, end)),
                Rule::Exact,
                false,
            )
        } else if rng.random_bool(0.15) && !clean {
            // As if the end of the log had never reached the disk.
            let at = rng.random_range(0..end.max(1));
            let len = end - at;
            f.write(at, &vec![0; len as usize]);
            (
                format!("{name}: zeros from {at} to the end"),
                Rule::Prefix(m.image.damaged_tail(&image)),
                false,
            )
        } else {
            let old_name = old.image.segments().last().cloned();
            let stale = old_name
                .filter(|n| *n == name)
                .map(|n| &old.image.files[&n]);
            let foreign = w
                .other
                .image
                .segments()
                .last()
                .map(|n| &w.other.image.files[n]);
            let from = if rng.random_bool(0.3) {
                group.min(end)
            } else {
                0
            };
            let to = (end + 2 * FRAME_BYTES).min(f.len);
            let what = hurt(rng, f, (from, to), stale, foreign);
            // A closed database needs nothing of its log.
            let rule = if clean {
                Rule::Exact
            } else {
                Rule::Prefix(m.image.damaged_tail(&image))
            };
            (format!("{name}: {what}"), rule, false)
        }
    } else {
        let stale = old.image.files.get(CONTROL);
        let foreign = w.other.image.files.get(CONTROL);
        let f = image.files.get_mut(CONTROL).expect("CONTROL");
        let end = f.len;
        if which == 8 {
            (
                format!("CONTROL: {}", resize(rng, f, end)),
                Rule::Exact,
                false,
            )
        } else {
            (
                format!("CONTROL: {}", hurt(rng, f, (0, end), stale, foreign)),
                Rule::Exact,
                false,
            )
        }
    };
    Case {
        what: format!("{} {what}", if clean { "closed:" } else { "open:" }),
        image,
        way: Way::Open,
        rule,
        must_report,
    }
}

/// A case whose files come from two moments or two databases, or lack one.
fn mixed(rng: &mut ChaCha8Rng, w: &World) -> Case {
    let clean = rng.random_bool(0.5);
    let m = if clean { &w.late_closed } else { &w.late };
    let mut image = m.image.clone();
    let names: Vec<String> = image.files.keys().cloned().collect();
    let name = names[rng.random_range(0..names.len())].clone();
    let is_log = parse_segment_name(name.as_ref()).is_some();
    let (what, rule) = match rng.random_range(0..3) {
        0 => {
            image.files.remove(&name);
            (format!("no {name}"), Rule::Exact)
        }
        k => {
            let from = match (k, clean) {
                (1, true) => &w.early_closed,
                (1, false) => &w.early,
                _ => &w.other,
            };
            let from_name = if is_log {
                from.image.segments().last().cloned()
            } else {
                Some(name.clone())
            };
            let file = from_name.and_then(|n| from.image.files.get(&n));
            image
                .files
                .insert(name.clone(), file.cloned().unwrap_or_default());
            let who = if k == 1 {
                "an earlier moment"
            } else {
                "another database"
            };
            // Every file names its database (rmp #489).
            let rule = if k == 2 {
                Rule::Refused
            } else if is_log {
                Rule::Prefix(usize::MAX)
            } else {
                Rule::Exact
            };
            (format!("{name} of {who}"), rule)
        }
    };
    Case {
        what: format!("{} {what}", if clean { "closed:" } else { "open:" }),
        image,
        way: Way::Open,
        rule,
        must_report: false,
    }
}

/// A case whose damage the checksums cannot see: a page changed and sealed
/// again, an older copy of a page, a `CONTROL` slot or a WAL frame changed
/// and sealed again.
fn sealed(rng: &mut ChaCha8Rng, w: &World) -> Case {
    let m = &w.late_closed;
    let mut image = m.image.clone();
    let data = data_name(1);
    let which = rng.random_range(0..20);
    let what = if which < 17 {
        let f = image.files.get_mut(&data).expect("the data file");
        let was = m.image.files[&data].clone();
        loop {
            let p = rng.random_range(0..m.pages);
            let at = p * PAGE_BYTES;
            let mut b = f.read(at, PAGE_BYTES);
            let what = match rng.random_range(0..10) {
                0 => {
                    let old = &w.early_closed.image.files[&data];
                    if p >= w.early_closed.pages {
                        continue;
                    }
                    b = old.read(at, PAGE_BYTES);
                    format!("page {p}: an older copy")
                }
                1 => {
                    let q = rng.random_range(0..m.pages);
                    b = f.read(q * PAGE_BYTES, PAGE_BYTES);
                    format!("page {p}: the content of page {q}")
                }
                k => {
                    // Half in the header and the slots, half anywhere.
                    let end = if k < 6 { 80 } else { PAGE_SIZE };
                    let mut s = format!("page {p}:");
                    for _ in 0..rng.random_range(1..=2) {
                        let i = rng.random_range(4..end);
                        let v = match rng.random_range(0..3) {
                            0 => b[i] ^ (1 << rng.random_range(0..8)),
                            1 => b[i].wrapping_add(1),
                            _ => rng.random(),
                        };
                        s.push_str(&format!(" [{i}] {:#04x} to {v:#04x}", b[i]));
                        b[i] = v;
                    }
                    s
                }
            };
            page::seal(&mut b, p);
            f.write(at, &b);
            if !f.equal(&was) {
                break format!(
                    "{what} (type {:?}, tree {})",
                    page::page_type(&b),
                    page::tree(&b)
                );
            }
        }
    } else {
        let f = image.files.get_mut(CONTROL).expect("CONTROL");
        let slot = rng.random_range(0..2u64) * SLOT_SIZE as u64;
        match control::decode(&f.read(slot, SLOT_SIZE as u64)) {
            None => {
                f.write(0, &[1, 2, 3, 4]);
                "CONTROL: a broken first slot".to_owned()
            }
            Some((mut c, seq)) => {
                let less = |rng: &mut ChaCha8Rng, v: u64| rng.random_range(0..=v);
                let what = match rng.random_range(0..6) {
                    0 => {
                        c.commit_ts = less(rng, c.commit_ts);
                        "commit_ts"
                    }
                    1 => {
                        c.next_element_id = less(rng, c.next_element_id);
                        "next_element_id"
                    }
                    2 => {
                        c.next_catalog_id = less(rng, c.next_catalog_id);
                        "next_catalog_id"
                    }
                    3 => {
                        c.next_token_id = less(rng, c.next_token_id);
                        "next_token_id"
                    }
                    4 => {
                        c.redo_point = less(rng, c.redo_point);
                        "redo_point"
                    }
                    _ => {
                        c.clean_shutdown = !c.clean_shutdown;
                        "clean_shutdown"
                    }
                };
                f.write(slot, &control::encode(&c, seq + rng.random_range(0..3)));
                format!("CONTROL slot at {slot}: another {what}: {c:?}")
            }
        }
    };
    Case {
        what: format!("sealed: {what}"),
        image,
        way: Way::Open,
        rule: Rule::Reported,
        must_report: false,
    }
}

/// A damaged backup, or a damaged native dump.
fn artefact(rng: &mut ChaCha8Rng, w: &World) -> Case {
    let dump = rng.random_bool(0.4);
    let (mut image, way) = if dump {
        let files = [("d.dump".to_owned(), w.dump.clone())].into();
        let mode = [ImportMode::Transactional, ImportMode::FastLoad][rng.random_range(0..2)];
        (Image { files }, Way::Import(mode))
    } else {
        (w.backup.clone(), Way::Restore)
    };
    let names: Vec<String> = image.files.keys().cloned().collect();
    let name = names[rng.random_range(0..names.len())].clone();
    let f = image.files.get_mut(&name).expect("a file of the artefact");
    let what = match rng.random_range(0..10) {
        0 | 1 => {
            let end = f.len;
            resize(rng, f, end)
        }
        2 if !dump => {
            image.files.remove(&name);
            "missing".to_owned()
        }
        3 | 4 if !dump => {
            let from = if rng.random() {
                &w.early_backup
            } else {
                &w.other_backup
            };
            let same = from.files.get(&name);
            let file = same.or_else(|| from.segments().last().map(|n| &from.files[n]));
            *f = file.cloned().unwrap_or_default();
            "of another backup".to_owned()
        }
        _ => {
            let end = f
                .blocks
                .keys()
                .last()
                .map_or(f.len, |b| ((b + 1) * BLOCK).min(f.len));
            let (stale, foreign) = (
                w.early_backup.files.get(&name),
                w.other_backup.files.get(&name),
            );
            hurt(
                rng,
                f,
                (0, end),
                stale.filter(|_| !dump),
                foreign.filter(|_| !dump),
            )
        }
    };
    Case {
        what: format!("{way:?} {name}: {what}"),
        image,
        way,
        rule: Rule::Exact,
        must_report: false,
    }
}

/// Runs `cases` cases made by `make` and prints how they ended.
fn campaign(ctx: &mut TestContext, cases: usize, make: fn(&mut ChaCha8Rng, &World) -> Case) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime");
    let commits = ctx.next_in(6..=12usize);
    let w = rt.block_on(build(ctx, commits));
    drop(rt);
    // The undamaged files show their last state, so that a refusal below is
    // the damage's.
    let alone = ctx.config.nextest || ctx.config.one_test;
    let sound = [
        (&w.late.image, Way::Open),
        (&w.late_closed.image, Way::Open),
        (&w.backup, Way::Restore),
        (
            &Image {
                files: [("d.dump".to_owned(), w.dump.clone())].into(),
            },
            Way::Import(ImportMode::FastLoad),
        ),
    ];
    for (image, way) in sound {
        let case = Case {
            what: format!("undamaged {way:?}"),
            image: image.clone(),
            way,
            rule: Rule::Exact,
            must_report: false,
        };
        let dir = scratch(ctx);
        let run = run_case(dir.path().to_path_buf(), &case, w.schema.clone(), true);
        let seen = guarded(alone, run).unwrap_or_else(|e| panic!("{}: {e}", case.what));
        let end = judge(
            case.rule,
            &w.late.states,
            &seen,
            matches!(way, Way::Import(_)),
        );
        assert_eq!(end, Ok(End::Same), "{}: {:?}", case.what, seen.refused);
        assert!(!seen.error() && !seen.reported(), "{}", case.what);
    }
    // What the damage makes of a scan is for the integrity check to report,
    // as in a release build, not for the assertions of a test build. A
    // thread of a case may outlive it, so this holds for the whole run.
    let _off = alone.then(crate::storage::btree::scan_check::suspend);
    let mut ends: BTreeMap<End, usize> = BTreeMap::new();
    let mut failures = Vec::new();
    // One case alone, to look into a failure: `LPG_DAMAGE_CASE=<number>`.
    let only: Option<usize> = std::env::var("LPG_DAMAGE_CASE")
        .ok()
        .and_then(|v| v.parse().ok());
    for i in 0..cases {
        let mut rng = ctx.stream(&format!("damage-{i}"));
        let case = make(&mut rng, &w);
        if only.is_some_and(|o| o != i) {
            continue;
        }
        let dir = scratch(ctx);
        let reopen = i % 3 == 0;
        let run = run_case(dir.path().to_path_buf(), &case, w.schema.clone(), reopen);
        let r = guarded(alone, run).and_then(|seen| {
            if only.is_some() {
                eprintln!(
                    "case {i}: {}: refused {:?}, read {:?}, check {:?}",
                    case.what,
                    seen.refused,
                    seen.state.as_ref().map(|s| s.as_ref().err()),
                    seen.check
                );
            }
            let model = matches!(case.way, Way::Import(_));
            let end = judge(case.rule, &w.late.states, &seen, model)?;
            if case.must_report && !seen.error() && !seen.reported() {
                return Err("neither a read nor the check reports the damaged page".to_owned());
            }
            Ok(end)
        });
        match r {
            Ok(end) => *ends.entry(end).or_default() += 1,
            // The scan checks stay on beside other tests of this process.
            Err(e) if !alone && e.contains("scan check:") => {
                *ends.entry(End::ReadFailed).or_default() += 1;
            }
            Err(e) => {
                let e: String = e.chars().take(1500).collect();
                failures.push(format!("case {i}: {}: {e}", case.what));
                if failures.len() == 12 {
                    break;
                }
            }
        }
    }
    eprintln!(
        "NOTE: damage: {cases} cases, {} states, {} pages: {ends:?}",
        w.late.states.len(),
        w.late_closed.pages
    );
    assert!(
        failures.is_empty(),
        "{} wrong:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The cases of a run: `n` by default, forty times more when nightly.
fn budget(ctx: &mut TestContext, n: usize) -> usize {
    let n = ctx.at_least(n);
    if ctx.config.nightly { n * 40 } else { n }
}

lpg_test! {
    /// Bits, sectors and pages of the data file, the WAL segments and
    /// `CONTROL` changed, moved, replaced or cut: an error, or an allowed
    /// state.
    fn damaged_files_give_an_error_or_an_allowed_state(ctx) {
        let n = budget(ctx, 60);
        campaign(ctx, n, detected);
    }
}

lpg_test! {
    /// A file missing, or taken from an earlier moment or another database.
    fn files_of_two_databases_or_moments_do_not_mix(ctx) {
        let n = budget(ctx, 20);
        campaign(ctx, n, mixed);
    }
}

lpg_test! {
    /// Pages and `CONTROL` slots changed under a valid checksum: what the
    /// reads show, the integrity check reports.
    fn the_check_reports_damage_below_the_checksum(ctx) {
        let n = budget(ctx, 80);
        campaign(ctx, n, sealed);
    }
}

lpg_test! {
    /// A damaged backup is not restored and a damaged dump not imported.
    fn a_damaged_backup_or_dump_is_refused(ctx) {
        let n = budget(ctx, 40);
        campaign(ctx, n, artefact);
    }
}

/// rmp #476: a closed database with the data file of another database, or
/// with its own of an earlier moment, does not open: the statistics in the
/// data file are of another commit than `CONTROL`.
#[test]
fn a_data_file_of_another_moment_or_database_is_refused() {
    use crate::query::exec::tests::support::rows;
    let base = tempfile::tempdir_in(crate::test_support::graph_base()).expect("a directory");
    let make = |name: &str, statements: usize| -> PathBuf {
        let dir = base.path().join(name);
        std::fs::create_dir(&dir).expect("a directory");
        let e = Engine::create_tuned(&dir, no_flush(), CAP, OWNER, sink(), tuning());
        let e = e.expect("create");
        for i in 0..statements {
            rows(&e, &format!("INSERT (:{name} {{uid: {i}}})"));
        }
        e.close().expect("close");
        dir
    };
    let reopen = |dir: &Path| Engine::open_tuned(dir, no_flush(), CAP, sink(), tuning()).map(drop);
    let data = data_name(1);
    let (a, b) = (make("A", 3), make("B", 5));
    let old = std::fs::read(a.join(&data)).expect("read");
    let e = Engine::open_tuned(&a, no_flush(), CAP, sink(), tuning()).expect("open");
    rows(&e, "INSERT (:A {uid: 9})");
    e.close().expect("close");
    let sound = std::fs::read(a.join(&data)).expect("read");
    let foreign = std::fs::read(b.join(&data)).expect("read");
    for (what, file) in [("another database", foreign), ("an earlier moment", old)] {
        std::fs::write(a.join(&data), file).expect("write");
        let r = reopen(&a);
        assert!(
            matches!(r, Err(crate::storage::error::Error::Corruption(_))),
            "the data file of {what}: {r:?}"
        );
    }
    std::fs::write(a.join(&data), sound).expect("write");
    reopen(&a).expect("the sound file opens");
}

/// The commit timestamp in the valid `CONTROL` slot with the higher
/// sequence number.
fn stamp(image: &Image) -> u64 {
    let f = &image.files[CONTROL];
    (0..2)
        .filter_map(|i| control::decode(&f.read(i * SLOT_SIZE as u64, SLOT_SIZE as u64)))
        .max_by_key(|(_, sequence)| *sequence)
        .expect("a valid slot")
        .0
        .commit_ts
}

/// rmp #489: the data file or the log of another database with the same
/// commit timestamp and the same log positions, as one script gives two
/// databases, is refused before anything is written, replayed or removed;
/// after a clean close and after a crash, and also when page 0 is torn.
#[test]
fn files_of_a_database_with_the_same_commits_are_refused() {
    use crate::query::exec::tests::support::rows;
    let base = tempfile::tempdir_in(crate::test_support::graph_base()).expect("a directory");
    let tuned = |dir: &Path| Engine::open_tuned(dir, no_flush(), CAP, sink(), tuning());
    // The files after a crash and after a clean close.
    let make = |name: &str| -> [Image; 2] {
        let dir = base.path().join(name);
        std::fs::create_dir(&dir).expect("a directory");
        let e = Engine::create_tuned(&dir, no_flush(), CAP, OWNER, sink(), tuning());
        let e = e.expect("create");
        crate::tx::tests::pause_gc(&e);
        rows(&e, &format!("INSERT (:{name} {{uid: 1}})"));
        e.checkpoint().expect("checkpoint");
        // Changes page 0 after the checkpoint.
        rows(&e, "CREATE GRAPH g ANY");
        rows(&e, &format!("INSERT (:{name} {{uid: 2}})"));
        let crashed = Image::of(&dir);
        e.close().expect("close");
        [crashed, Image::of(&dir)]
    };
    let (a, b) = (make("A"), make("B"));
    let (data, log) = (data_name(1), segment_name(1, 0));
    for (a, b) in a.iter().zip(&b) {
        assert_eq!(stamp(a), stamp(b), "precondition: equal timestamps");
    }
    let sets: [&[&str]; 3] = [&[&data], &[&log], &[&data, &log]];
    let torn = |image: &mut Image| {
        let f = image.files.get_mut(&data).expect("the data file");
        f.write(SECTOR, &vec![0; (PAGE_BYTES - SECTOR) as usize]);
    };
    let mut wrong = Vec::new();
    let mut n = 0;
    let mut place = |image: &Image| {
        n += 1;
        let dir = base.path().join(format!("case-{n}"));
        std::fs::create_dir(&dir).expect("a directory");
        image.save_database(&dir);
        dir
    };
    for (state, a) in ["crashed", "closed"].into_iter().zip(&a) {
        for (from, b) in ["crashed", "closed"].into_iter().zip(&b) {
            for names in sets {
                for tear in [false, true] {
                    let mut image = a.clone();
                    for &name in names {
                        image.files.insert(name.to_owned(), b.files[name].clone());
                    }
                    if tear {
                        torn(&mut image);
                    }
                    let dir = place(&image);
                    // A successful open would remove it.
                    std::fs::write(dir.join("data-9"), b"").expect("a leftover");
                    let before = crate::test_support::snapshot(&dir);
                    let what = format!("A {state}, {names:?} of B {from}, torn page 0: {tear}");
                    match tuned(&dir) {
                        Err(crate::storage::error::Error::Corruption(e))
                            if e.contains("belongs to another database") => {}
                        r => wrong.push(format!("{what}: {:?}", r.map(drop))),
                    }
                    if crate::test_support::snapshot(&dir) != before {
                        wrong.push(format!("{what}: the open changed the files"));
                    }
                    std::fs::remove_dir_all(&dir).expect("remove a case");
                }
            }
        }
        // Its own files open, page 0 torn by the crash too.
        let mut own = a.clone();
        if state == "crashed" {
            torn(&mut own);
        }
        let e = tuned(&place(&own)).expect("its own files open");
        assert_eq!(rows(&e, "MATCH (n:A) RETURN n").len(), 2, "{state}");
        e.close().expect("close");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
