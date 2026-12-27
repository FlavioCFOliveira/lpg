//! The LDBC SNB Interactive v1 suite (rmp #110; TS-30 Datasets): lpg's GQL
//! reads and updates give the results the Neo4j reference implementation
//! gave on the SF0.1 social network, line by line of LDBC's validation file.
//!
//! - **Binding** (no dataset, every run): every translated GQL file of
//!   `src/suites/ldbc_snb/` parses and binds (`Session::explain`), with the
//!   parameters `params_of` maps from an operation of the validation file's
//!   key set, and every not expressible file holds no statement.
//! - **`quick`** (`LPG_TEST_DATASETS=1`, database under `temp_dir()`):
//!   1. the SF0.1 archive is extracted once and converted
//!      ([`SnbConverter`]), and the validation member is extracted once;
//!   2. the graph is loaded by the bulk path and by the parallel path with
//!      *K* sessions (`RandomEnv::ingest_sessions`), and both digests are
//!      checked equal ([`check_equivalence`]);
//!   3. R-LDBCI's indexes are created on both graphs ([`INDEXES`]);
//!   4. every translated read runs on seeded parameters drawn from the
//!      graph twice on the bulk graph and once on the parallel graph; the
//!      three results must be equal ([`reads_agree`]): determinism, and
//!      the two ingestion paths give the same answers, not only the same
//!      elements;
//!   5. the validation file is replayed on the bulk graph in file order
//!      ([`replay`]): every update applied, every read of a translated type
//!      compared with its expected result; the first mismatch fails with
//!      its line;
//!   6. the per-type counts and the digest are printed (`NOTE: ldbc-snb`).
//! - **`monster`** (`LPG_TEST_DATASETS=full` and `LPG_TEST_MONSTER=1`,
//!   database under `persistent_dir()`): SF1, steps 1 to 4 and no
//!   validation file (rmp #110 TR, monster tier); the peak space is
//!   printed for the `TEST` comment.
//!
//! The indexes are R-LDBCI's (`cypher/scripts/indices.cypher` @ `11db98c`,
//! Apache-2.0): a uniqueness constraint on `id` of each label it names
//! becomes a Range index on `id` (lpg's converter already keeps one row
//! per identifier), and each of its six property indexes a Range index.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;
use serde_json::Value as J;

use super::catalogue::{DatasetFile, Tier, cache_dir};
use super::ingest::{ParallelOptions, space_used};
use super::ldbc_snb::{
    Kind, On, OpType, REFUSE_UPDATES, SnbConverter, Status, extract_member, extract_tar_zst, gql,
    is_graph_file, params_of, read_spec, replay, run_read, status,
};
use super::prepare::{Converter as _, publish_bench_manifest};
use super::{check_equivalence, prepare};
use crate::test_support::algo::rows;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::test_support::random::{fmix64, format_seed, murmur3};
use crate::test_support::{OWNER, TestContext};
use crate::types::Value;
use crate::{Database, Entity, IndexKind, Parameters, Session};

/// The most node rows of one transactional import of the parallel path
/// (as `portal_base_tests::NODE_BATCH`).
const NODE_BATCH: usize = 1000;

/// The reads in flight at once, in the drawn reads and in the replay: half
/// the cores the machine offers, at least 2. Harness parallelism only: the
/// engine's environment (runtime, `concurrency`, *K*) stays seed-drawn.
/// Measured on 16 cores (rmp #110 FINDING, 2026-12-12): 8 reads in flight
/// replayed 2 000 lines in 141 s at 8.7 cores; 16 in flight took 174-221 s
/// at 9.8-10.7 cores (the machine saturated), and at 16 MiB 13 of the 180
/// drawn reads were refused by the memory cap and run again alone.
fn readers() -> usize {
    std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).max(2))
}

/// The bulk graph: the validation replay runs here.
const GRAPH: &str = "/public/lpg";

/// R-LDBCI's indexes (module documentation): label and property.
const INDEXES: &[(&str, &str)] = &[
    ("City", "id"),
    ("Comment", "id"),
    ("Country", "id"),
    ("Forum", "id"),
    ("Message", "id"),
    ("Organisation", "id"),
    ("Person", "id"),
    ("Post", "id"),
    ("Tag", "id"),
    ("Country", "name"),
    ("Message", "creationDate"),
    ("Person", "firstName"),
    ("Post", "creationDate"),
    ("Tag", "name"),
    ("TagClass", "name"),
];

/// An operation of each translated read type and of each update type with
/// the key set of the SF0.1 validation file (measured on 2026-12-12) and
/// synthetic values.
fn sample_operation(ty: OpType) -> &'static str {
    match ty {
        OpType::Complex(1) => r#"{"personIdQ1":1,"firstName":"a","limit":20}"#,
        OpType::Complex(2) => r#"{"personIdQ2":1,"maxDate":2,"limit":20}"#,
        OpType::Complex(3) => {
            r#"{"personIdQ3":1,"countryXName":"a","countryYName":"b","startDate":2,"durationDays":3,"limit":20}"#
        }
        OpType::Complex(4) => r#"{"personIdQ4":1,"startDate":2,"durationDays":3,"limit":10}"#,
        OpType::Complex(5) => r#"{"personIdQ5":1,"minDate":2,"limit":20}"#,
        OpType::Complex(6) => r#"{"personIdQ6":1,"tagName":"a","limit":10}"#,
        OpType::Complex(7) => r#"{"personIdQ7":1,"limit":20}"#,
        OpType::Complex(8) => r#"{"personIdQ8":1,"limit":20}"#,
        OpType::Complex(9) => r#"{"personIdQ9":1,"maxDate":2,"limit":20}"#,
        OpType::Complex(10) => r#"{"personIdQ10":1,"month":2,"limit":10}"#,
        OpType::Complex(11) => {
            r#"{"personIdQ11":1,"countryName":"a","workFromYear":2000,"limit":10}"#
        }
        OpType::Complex(12) => r#"{"personIdQ12":1,"tagClassName":"a","limit":20}"#,
        OpType::Complex(13) => r#"{"person1IdQ13StartNode":1,"person2IdQ13EndNode":2}"#,
        OpType::Complex(14) => r#"{"person1IdQ14StartNode":1,"person2IdQ14EndNode":2}"#,
        OpType::Short(1) => r#"{"personIdSQ1":1}"#,
        OpType::Short(2) => r#"{"personIdSQ2":1,"limit":10}"#,
        OpType::Short(3) => r#"{"personIdSQ3":1}"#,
        OpType::Short(4) => r#"{"messageIdContent":1}"#,
        OpType::Short(5) => r#"{"messageIdCreator":1}"#,
        OpType::Short(6) => r#"{"messageForumId":1}"#,
        OpType::Short(7) => r#"{"messageRepliesId":1}"#,
        OpType::Update(1) => {
            r#"{"personId":1,"personFirstName":"a","personLastName":"b","gender":"c","birthday":2,"creationDate":3,"locationIp":"d","browserUsed":"e","cityId":4,"languages":["f"],"emails":["g"],"tagIds":[5],"studyAt":[],"workAt":[{"organizationId":6,"year":2000}]}"#
        }
        OpType::Update(2) => r#"{"personId":1,"postId":2,"creationDate":3}"#,
        OpType::Update(3) => r#"{"personId":1,"commentId":2,"creationDate":3}"#,
        OpType::Update(4) => {
            r#"{"forumId":1,"forumTitle":"a","creationDate":2,"moderatorPersonId":3,"tagIds":[4]}"#
        }
        OpType::Update(5) => r#"{"forumId":1,"personId":2,"joinDate":3}"#,
        OpType::Update(6) => {
            r#"{"postId":1,"imageFile":"","creationDate":2,"locationIp":"a","browserUsed":"b","language":"c","content":"d","length":1,"authorPersonId":3,"forumId":4,"countryId":5,"tagIds":[6]}"#
        }
        OpType::Update(7) => {
            r#"{"commentId":1,"creationDate":2,"locationIp":"a","browserUsed":"b","content":"c","length":1,"countryId":3,"replyToPostId":-1,"tagIds":[4],"authorPersonId":5,"replyToCommentId":6}"#
        }
        OpType::Update(8) => r#"{"person1Id":1,"person2Id":2,"creationDate":3}"#,
        other => panic!("{} has no sample operation", other.code()),
    }
}

/// Whether `text` holds a statement: anything but white space after its
/// leading `/* … */` comment.
fn has_statement(text: &str) -> bool {
    let rest = text.trim_start();
    let rest = rest
        .strip_prefix("/*")
        .and_then(|r| r.split_once("*/"))
        .map_or(rest, |(_, after)| after);
    !rest.trim().is_empty()
}

lpg_test! {
    /// rmp #110, #206: every translated GQL file parses and binds with the
    /// parameters of its type; every not expressible file holds no
    /// statement; every type is translated (rmp #206).
    async fn every_translated_snb_statement_parses_and_binds(ctx) {
        // Binding is checked, not the handling of refused reservations:
        // the cranky accountant's random 51N72 would fail an EXPLAIN that
        // binds (seed 6D32E9798D0BE0A3:A95F1D9853A42368, rmp #172).
        ctx.env().suppress(Suppress::Cranky);
        let db = ctx.new_database().await;
        let s = db.session(OWNER, None, None).await.expect("a session");
        let mut count = BTreeMap::new();
        for ty in OpType::all() {
            let st = status(ty);
            *count.entry(format!("{st:?}").split('(').next().unwrap_or("").to_owned()).or_insert(0) += 1;
            if st == Status::NotExpressible {
                assert!(!has_statement(gql(&ty.name())), "{} is not expressible but holds a statement", ty.code());
                continue;
            }
            let op: J = serde_json::from_str(sample_operation(ty)).expect("a sample operation");
            let op = op.as_object().expect("an object");
            let params = params_of(ty, op).unwrap_or_else(|e| panic!("{}: {e}", ty.code()));
            s.explain(&format!("USE {GRAPH}\n{}", gql(&ty.name())), params)
                .await
                .unwrap_or_else(|e| panic!("{} does not bind: {e}; {:?}", ty.code(), e.cause()));
        }
        assert_eq!(
            count,
            BTreeMap::from([("Translated".to_owned(), 29)]),
            "the coverage of rmp #110 and #206: every type"
        );
        drop(s);
        db.close().await.expect("close");
    }
}

lpg_test! {
    /// rmp #191: an update that the memory cap refuses while reads are in
    /// flight runs again alone, once; a second refusal fails the replay
    /// with its line and leaves the update unapplied. Refusals are
    /// injected ([`REFUSE_UPDATES`]); the update is IU8 on a graph of two
    /// persons.
    async fn a_cap_refused_update_runs_again_alone_once(ctx) {
        // Three sessions and a commit of two nodes need more than
        // `MIN_CAP`, which holds one node: its commit reservation refuses
        // the first insert (seed 32D185478D0A5D9C:A31F0F201E7C7DA7).
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = db.session(OWNER, None, None).await.expect("a session");
        query(&s, &format!("USE {GRAPH} INSERT (:Person {{id: 1}}), (:Person {{id: 2}})"), Parameters::new()).await;
        let knows = |s: &Session| {
            let gql = format!("USE {GRAPH} MATCH (:Person)-[e:KNOWS]->(:Person) RETURN COUNT(e) AS n");
            let s = s.clone();
            async move { int(&query(&s, &gql, Parameters::new()).await[0][0]) }
        };
        let dir = tempfile::tempdir().expect("a directory");
        let file = |name: &str, line: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, format!("{line}\n")).expect("write");
            p
        };
        let readers = || async {
            let mut v = Vec::new();
            for _ in 0..2 {
                v.push(db.session(OWNER, None, None).await.expect("a session"));
            }
            v
        };
        // One refusal: run again alone, applied once.
        let once = file("once.csv", r#"{"person1Id":1,"person2Id":2,"creationDate":3}|"-1""#);
        REFUSE_UPDATES.store(1, std::sync::atomic::Ordering::Relaxed);
        let r = replay(&s, readers().await, GRAPH, &once).await.expect("the replay passes");
        assert_eq!((r.lines, r.update_rerun), (1, 1));
        assert_eq!(knows(&s).await, 2, "IU8 inserts its two KNOWS edges once");
        // Two refusals: the replay fails at the line; nothing applied.
        let twice = file("twice.csv", r#"{"person1Id":2,"person2Id":1,"creationDate":4}|"-1""#);
        REFUSE_UPDATES.store(2, std::sync::atomic::Ordering::Relaxed);
        let e = replay(&s, readers().await, GRAPH, &twice).await.expect_err("a second refusal fails");
        assert!(e.contains("validation line 1, IU8") && e.contains("51N72"), "{e}");
        assert_eq!(REFUSE_UPDATES.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(knows(&s).await, 2, "the refused update is not applied");
        drop(s);
        db.close().await.expect("close");
    }
}

/// Creates [`INDEXES`] on `graph` and waits until each is online.
async fn create_indexes(db: &Database, s: &Session, graph: &str) {
    for (label, prop) in INDEXES {
        let id = s
            .create_index(graph, IndexKind::Range, Entity::Node, label, &[*prop])
            .await
            .unwrap_or_else(|e| panic!("index {label}({prop}) on {graph}: {e}"));
        let e = db.engine_handle();
        crate::api::blocking(move || e.wait_index(id))
            .await
            .expect("the blocking pool runs the wait")
            .unwrap_or_else(|e| panic!("index {label}({prop}) on {graph}: {e}"));
    }
}

async fn query(s: &Session, gql: &str, params: Parameters) -> Vec<Vec<Value>> {
    rows(s, gql, params)
        .await
        .unwrap_or_else(|e| panic!("{gql}: {e}"))
}

fn int(v: &Value) -> i64 {
    match v {
        Value::Int(i) => *i,
        other => panic!("not an integer: {other:?}"),
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.to_string(),
        other => panic!("not a string: {other:?}"),
    }
}

/// Values of `graph` the drawn parameters come from, each sorted.
struct Pools {
    persons: Vec<i64>,
    countries: Vec<String>,
    tags: Vec<String>,
    /// Persons' first names (IC1), with repeats removed.
    first_names: Vec<String>,
    /// Tag class names (IC12).
    tag_classes: Vec<String>,
}

impl Pools {
    async fn of(s: &Session, graph: &str) -> Pools {
        let col = |r: Vec<Vec<Value>>| r.into_iter().map(|mut r| r.swap_remove(0));
        let mut persons: Vec<i64> = col(query(
            s,
            &format!("USE {graph} MATCH (p:Person) RETURN p.id AS id"),
            Parameters::new(),
        )
        .await)
        .map(|v| int(&v))
        .collect();
        persons.sort_unstable();
        let mut countries: Vec<String> = col(query(
            s,
            &format!("USE {graph} MATCH (c:Country) RETURN c.name AS n"),
            Parameters::new(),
        )
        .await)
        .map(|v| text(&v))
        .collect();
        countries.sort();
        let mut tags: Vec<String> = col(query(
            s,
            &format!("USE {graph} MATCH (t:Tag) RETURN t.name AS n"),
            Parameters::new(),
        )
        .await)
        .map(|v| text(&v))
        .collect();
        tags.sort();
        assert!(
            !persons.is_empty() && countries.len() >= 2 && !tags.is_empty(),
            "the graph has persons, countries and tags"
        );
        // The IC3 and IC6 translations match a country and a tag by name,
        // as the source does after its lookups by name.
        for (what, names) in [("country", &countries), ("tag", &tags)] {
            let mut d = names.clone();
            d.dedup();
            assert_eq!(d.len(), names.len(), "two {what} nodes share a name");
        }
        let mut first_names: Vec<String> = col(query(
            s,
            &format!("USE {graph} MATCH (p:Person) RETURN p.firstName AS n"),
            Parameters::new(),
        )
        .await)
        .map(|v| text(&v))
        .collect();
        first_names.sort();
        first_names.dedup();
        let mut tag_classes: Vec<String> = col(query(
            s,
            &format!("USE {graph} MATCH (t:TagClass) RETURN t.name AS n"),
            Parameters::new(),
        )
        .await)
        .map(|v| text(&v))
        .collect();
        tag_classes.sort();
        assert!(
            !first_names.is_empty() && !tag_classes.is_empty(),
            "the graph has first names and tag classes"
        );
        Pools {
            persons,
            countries,
            tags,
            first_names,
            tag_classes,
        }
    }
}

fn choose<'a, T>(rng: &mut ChaCha8Rng, v: &'a [T]) -> &'a T {
    &v[rng.random_range(0..v.len())]
}

/// An operation of the translated read `ty` drawn by `rng` from `pools`
/// and the graph: persons, messages, names and dates that exist.
async fn draw(
    rng: &mut ChaCha8Rng,
    s: &Session,
    graph: &str,
    pools: &Pools,
    ty: OpType,
) -> serde_json::Map<String, J> {
    let person = *choose(rng, &pools.persons);
    // A date and a message of a person's messages (sorted by id); a
    // person without one gives the date 0 and the message -1.
    let mut messages: Vec<(i64, i64)> = query(
        s,
        &format!(
            "USE {graph} MATCH (m:Message)-[:HAS_CREATOR]->(:Person {{id: $p}}) \
             RETURN m.id AS id, m.creationDate AS d"
        ),
        Parameters::from([("p".to_owned(), Value::Int(person))]),
    )
    .await
    .iter()
    .map(|r| (int(&r[0]), int(&r[1])))
    .collect();
    messages.sort_unstable();
    let (message, date) = if messages.is_empty() {
        (-1, 0)
    } else {
        *choose(rng, &messages)
    };
    let other = *choose(rng, &pools.persons);
    let country = |rng: &mut ChaCha8Rng| choose(rng, &pools.countries).clone();
    let days = rng.random_range(1..=60i64);
    let op = match ty {
        OpType::Complex(1) => serde_json::json!({
            "personIdQ1": person, "firstName": choose(rng, &pools.first_names)}),
        OpType::Complex(2) => serde_json::json!({"personIdQ2": person, "maxDate": date}),
        OpType::Complex(3) => serde_json::json!({
            "personIdQ3": person, "countryXName": country(rng), "countryYName": country(rng),
            "startDate": date, "durationDays": days}),
        OpType::Complex(4) => {
            serde_json::json!({"personIdQ4": person, "startDate": date, "durationDays": days})
        }
        OpType::Complex(5) => serde_json::json!({"personIdQ5": person, "minDate": date}),
        OpType::Complex(6) => {
            serde_json::json!({"personIdQ6": person, "tagName": choose(rng, &pools.tags)})
        }
        OpType::Complex(7) => serde_json::json!({"personIdQ7": person}),
        OpType::Complex(8) => serde_json::json!({"personIdQ8": person}),
        OpType::Complex(9) => serde_json::json!({"personIdQ9": person, "maxDate": date}),
        OpType::Complex(10) => serde_json::json!({
            "personIdQ10": person, "month": rng.random_range(1..=12i64)}),
        OpType::Complex(11) => serde_json::json!({
            "personIdQ11": person, "countryName": country(rng),
            "workFromYear": rng.random_range(1998..=2013i64)}),
        OpType::Complex(12) => serde_json::json!({
            "personIdQ12": person, "tagClassName": choose(rng, &pools.tag_classes)}),
        OpType::Complex(13) => {
            serde_json::json!({"person1IdQ13StartNode": person, "person2IdQ13EndNode": other})
        }
        OpType::Complex(14) => {
            serde_json::json!({"person1IdQ14StartNode": person, "person2IdQ14EndNode": other})
        }
        OpType::Short(1) => serde_json::json!({"personIdSQ1": person}),
        OpType::Short(2) => serde_json::json!({"personIdSQ2": person}),
        OpType::Short(3) => serde_json::json!({"personIdSQ3": person}),
        OpType::Short(4) => serde_json::json!({"messageIdContent": message}),
        OpType::Short(5) => serde_json::json!({"messageIdCreator": message}),
        OpType::Short(6) => serde_json::json!({"messageForumId": message}),
        OpType::Short(7) => serde_json::json!({"messageRepliesId": message}),
        other => panic!("{} is not a translated read", other.code()),
    };
    match op {
        J::Object(o) => o,
        _ => unreachable!("an object"),
    }
}

/// The rows of a result in a canonical order: the reads order their rows by
/// the reference's sort keys, but two graphs may order rows equal in every
/// sort key differently, so the graphs are compared as multisets (Turso's
/// `query-result-oracle` compares result rows as a multiset,
/// `testing/query-result-oracle/lib.rs` @ `1ce6968`). A node or edge value
/// is its graph's element identifier, which differs between two graphs of
/// equal content, so it is compared as a mere element (IC11 returns its
/// `WORK_AT` edge to keep two equal rows apart). A column the driver
/// compares as a set (IC1's lists, IC12's `tagNames`: [`Kind::TextSet`],
/// [`Kind::OrgSet`]) is a list collected in the order of a graph's rows, so
/// its elements are sorted.
fn canonical(ty: OpType, columns: &[String], rows: &[Vec<Value>]) -> Vec<String> {
    let sets: Vec<usize> = read_spec(ty)
        .map(|spec| {
            spec.fields
                .iter()
                .filter(|f| matches!(f.kind, Kind::TextSet | Kind::OrgSet))
                .filter_map(|f| columns.iter().position(|c| c == f.column))
                .collect()
        })
        .unwrap_or_default();
    let mut v: Vec<String> = rows
        .iter()
        .map(|r| {
            let r: Vec<String> = r
                .iter()
                .enumerate()
                .map(|(i, x)| match x {
                    Value::Node(_) => "node".to_owned(),
                    Value::Edge(_) => "edge".to_owned(),
                    Value::List(l) if sets.contains(&i) => {
                        let mut e: Vec<String> = l.iter().map(|y| format!("{y:?}")).collect();
                        e.sort();
                        format!("{e:?}")
                    }
                    other => format!("{other:?}"),
                })
                .collect();
            r.join("|")
        })
        .collect();
    v.sort();
    v
}

/// One drawn read: its type, its parameters and its text for messages.
#[derive(Clone)]
struct Drawn {
    ty: OpType,
    params: Parameters,
    what: String,
}

/// The rows of one read run, the same read run again, and its run on each
/// other graph.
type Runs = Vec<(Vec<String>, Vec<Vec<Value>>)>;

/// Runs `d` twice on `graphs[0]`, then once on each other graph, all on
/// session `s`, whose current graph is the last one used afterwards. The
/// graph is the session's, because `USE` holds up to the first `NEXT` only,
/// and the statement after it reads the session's graph. The error says
/// whether a statement was refused by the memory cap (51N72).
async fn run_drawn(s: &Session, graphs: &[String], d: &Drawn) -> Result<Runs, (bool, String)> {
    let mut out = Runs::new();
    for g in std::iter::once(&graphs[0]).chain(graphs) {
        let r = match current_graph(s, g).await {
            Ok(()) => run_read(On::Session(s), g, d.ty, d.params.clone()).await,
            Err(e) => Err(e),
        };
        out.push(r.map_err(|e| (e.starts_with("51N72"), format!("{} on {g}: {e}", d.what)))?);
    }
    Ok(out)
}

/// Makes `graph` the current graph of session `s`.
async fn current_graph(s: &Session, graph: &str) -> Result<(), String> {
    let set = format!("SESSION SET GRAPH {graph}");
    match rows(s, &set, Parameters::new()).await {
        Ok(_) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Step 4 (module documentation): `samples` drawn operations of every
/// translated read type, each run twice on `graphs[0]` (equal rows, in
/// order) and once on every other graph (equal rows as multisets). The
/// operations are drawn first, in a fixed order from `rng`; then they run
/// on the sessions `sessions` at once, one operation per session at a
/// time. An operation refused by the memory cap while others run is run
/// again alone afterwards; a refusal then fails. Returns the reads run, the
/// operations run again alone, and a digest of every result in draw order.
async fn reads_agree(
    sessions: &[Session],
    graphs: &[&str],
    rng: &mut ChaCha8Rng,
    samples: usize,
) -> (u64, u64, u64) {
    let s = &sessions[0];
    let pools = Pools::of(s, graphs[0]).await;
    let mut drawn = Vec::new();
    for ty in OpType::all() {
        if matches!(ty, OpType::Update(_)) || status(ty) == Status::NotExpressible {
            continue;
        }
        for _ in 0..samples {
            let op = draw(rng, s, graphs[0], &pools, ty).await;
            let what = format!("{} {}", ty.code(), J::Object(op.clone()));
            let params = params_of(ty, &op).unwrap_or_else(|e| panic!("{what}: {e}"));
            drawn.push(Drawn { ty, params, what });
        }
    }
    let graphs: Vec<String> = graphs.iter().map(|g| (*g).to_owned()).collect();
    let mut results: Vec<Option<Runs>> = vec![None; drawn.len()];
    let mut refused = Vec::new();
    let mut set = tokio::task::JoinSet::new();
    let mut free: Vec<Session> = sessions.to_vec();
    let mut next = 0;
    while next < drawn.len() || !set.is_empty() {
        while next < drawn.len()
            && let Some(sess) = free.pop()
        {
            let (d, graphs, i) = (drawn[next].clone(), graphs.clone(), next);
            set.spawn(async move {
                let r = run_drawn(&sess, &graphs, &d).await;
                (i, sess, r)
            });
            next += 1;
        }
        if let Some(j) = set.join_next().await {
            let (i, sess, r) = j.expect("a read task does not panic");
            free.push(sess);
            match r {
                Ok(runs) => results[i] = Some(runs),
                Err((true, _)) => refused.push(i),
                Err((false, e)) => panic!("{e}"),
            }
        }
    }
    let rerun = refused.len() as u64;
    for i in refused {
        let runs = run_drawn(s, &graphs, &drawn[i])
            .await
            .unwrap_or_else(|(_, e)| panic!("{e}"));
        results[i] = Some(runs);
    }
    // No other statement runs now, so a refusal here is a failure.
    for s in sessions {
        current_graph(s, &graphs[0])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let mut digest = 0u64;
    let mut runs = 0u64;
    for (d, r) in drawn.iter().zip(results) {
        let r = r.expect("every drawn read ran");
        let (first, again) = (&r[0], &r[1]);
        assert_eq!(first, again, "{}: two runs on {} differ", d.what, graphs[0]);
        for (g, other) in graphs[1..].iter().zip(&r[2..]) {
            assert_eq!(first.0, other.0, "{}: the columns on {g}", d.what);
            assert_eq!(
                canonical(d.ty, &first.0, &first.1),
                canonical(d.ty, &other.0, &other.1),
                "{}: {} and {g} differ",
                d.what,
                graphs[0]
            );
        }
        runs += r.len() as u64;
        digest = fmix64(
            digest.rotate_left(29)
                ^ murmur3(canonical(d.ty, &first.0, &first.1).join("\n").as_bytes()),
        );
    }
    (runs, rerun, digest)
}

/// The file of `files` whose name starts with `prefix`.
fn file<'a>(files: &'a [DatasetFile], prefix: &str) -> &'a DatasetFile {
    files
        .iter()
        .find(|f| f.entry.name.starts_with(prefix))
        .unwrap_or_else(|| panic!("no catalogue file {prefix}*"))
}

/// The suite on `tier` (module documentation).
fn ldbc_snb(ctx: &mut TestContext, tier: Tier) {
    // As the Portal BASE suite: this suite checks answers on a real
    // dataset; #108's generated datasets cover the cranky accountant, the
    // extreme caps and the spill override.
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap)
        .suppress(Suppress::SpillQuota);
    let files = ctx.dataset_files("snb", tier);
    eprintln!("NOTE: ldbc-snb {}: env {}", tier.name(), ctx.env());
    // One archive, of the quick tier, holds the validation file of every scale.
    let archive = ctx.dataset_files("snb", Tier::Quick);
    let validation = file(&archive, "validation_params-");
    let (data, member) = match tier {
        Tier::Quick => (
            file(&files, "social_network-sf0.1-"),
            "validation_params-sf0.1.csv",
        ),
        _ => (
            file(&files, "social_network-sf1-"),
            "validation_params-sf1.csv",
        ),
    };
    let cache = cache_dir();
    // Elapsed times locate a slow phase of the suite; nothing checks them.
    let started = std::time::Instant::now();
    let sources = extract_tar_zst(&cache, data, is_graph_file)
        .unwrap_or_else(|e| panic!("extract {}: {e}", data.entry.name));
    assert_eq!(
        sources.len(),
        31,
        "the graph CSV files of {}",
        data.entry.name
    );
    let vpath: PathBuf = extract_member(&cache, validation, member)
        .unwrap_or_else(|e| panic!("extract the validation file: {e}"));
    let p = prepare(&cache, &SnbConverter, &sources).unwrap_or_else(|e| panic!("prepare: {e}"));
    publish_bench_manifest(&cache, "snb", tier.name(), &p, Some(&vpath))
        .unwrap_or_else(|e| panic!("the benchmark manifest: {e}"));
    let tables: Vec<String> = SnbConverter.tables().into_iter().map(|t| t.name).collect();

    let k = ctx.env().ingest_sessions;
    let batch = ctx.stream("batch").random_range(64..=256);
    let retry_seed: u64 = ctx.stream("retry").random();
    let mut rng = ctx.stream("reads");
    let samples = if tier == Tier::Quick { 4 } else { 8 };
    let work = tempfile::Builder::new()
        .prefix("lpg-ldbc-snb-")
        .tempdir_in(ctx.dataset_dir(tier))
        .expect("a work directory");
    let rt = ctx.runtime();
    let (digest, reads, reads_digest, replayed, peak) = rt.block_on(async {
        let db = ctx.new_dataset_database(tier).await;
        let opts = ParallelOptions {
            batch,
            node_batch: Some(NODE_BATCH),
            key_index: true,
            interference: None,
            retry_seed,
        };
        let what = format!("ldbc-snb {} (K {k}, batch {batch})", tier.name());
        eprintln!(
            "NOTE: ldbc-snb {}: prepared, {:?} s",
            tier.name(),
            started.elapsed().as_secs()
        );
        let eq = check_equivalence(&db, &p, &[k], &opts, work.path(), &what).await;
        eprintln!(
            "NOTE: ldbc-snb {}: both paths loaded and equal, graph digest {}, {:?} s",
            tier.name(),
            format_seed(eq.digest.digest),
            started.elapsed().as_secs()
        );
        let s = db.session(OWNER, None, None).await.expect("a session");
        let parallel = format!("/public/k{k}");
        create_indexes(&db, &s, GRAPH).await;
        create_indexes(&db, &s, &parallel).await;
        eprintln!(
            "NOTE: ldbc-snb {}: indexes online, {:?} s",
            tier.name(),
            started.elapsed().as_secs()
        );
        // `readers()` sessions run the drawn reads at once, and twice as
        // many the replay's reads, two per read in flight, beside the
        // session `s` that applies the updates; their number changes no
        // result.
        let readers = readers();
        let mut sessions = Vec::new();
        for _ in 0..2 * readers {
            sessions.push(db.session(OWNER, None, None).await.expect("a session"));
        }
        let (reads, reads_rerun, reads_digest) =
            reads_agree(&sessions[..readers], &[GRAPH, &parallel], &mut rng, samples).await;
        eprintln!(
            "NOTE: ldbc-snb {}: drawn reads agree ({readers} at once, {reads_rerun} run again \
             alone after a memory-cap refusal), {:?} s",
            tier.name(),
            started.elapsed().as_secs()
        );
        // Only the quick tier replays its file: the benchmarks alone read that of SF1.
        let replayed = match tier {
            Tier::Quick => {
                let r = replay(&s, sessions, GRAPH, &vpath)
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
                eprintln!(
                    "NOTE: ldbc-snb {}: replayed, {:?} s",
                    tier.name(),
                    started.elapsed().as_secs()
                );
                Some(r)
            }
            _ => None,
        };
        let location = db.engine_handle().core().location.clone();
        let peak = eq.peak_bytes.max(space_used(&location));
        drop(s);
        db.close().await.expect("close");
        (eq.digest, reads, reads_digest, replayed, peak)
    });
    let rows: BTreeMap<&str, u64> = tables
        .iter()
        .zip(&p.merged.rows)
        .map(|(t, n)| (t.as_str(), *n))
        .collect();
    eprintln!(
        "NOTE: ldbc-snb {}: graph digest {} ({} nodes, {} edges; labels {:?}; types {:?}); rows \
         per table {rows:?}; {reads} drawn reads agree (results digest {}); peak database space \
         {peak} bytes",
        tier.name(),
        format_seed(digest.digest),
        digest.nodes,
        digest.edges,
        digest.labels,
        digest.types,
        format_seed(reads_digest)
    );
    if let Some(r) = replayed {
        let per_type: Vec<String> = r
            .per_type
            .iter()
            .map(|(ty, (done, skipped))| format!("{} {done}/{skipped}", ty.code()))
            .collect();
        eprintln!(
            "NOTE: ldbc-snb {}: validation replay: {} lines, {} reads and {} updates run again \
             alone after a memory-cap refusal; per type checked/skipped: {}",
            tier.name(),
            r.lines,
            r.rerun,
            r.update_rerun,
            per_type.join(", ")
        );
        // Every translated type was checked at least once, and no line of
        // a translated type was skipped.
        for ty in OpType::all() {
            let (done, skipped) = r.per_type.get(&ty).copied().unwrap_or((0, 0));
            if status(ty) == Status::NotExpressible {
                assert_eq!(done, 0, "{}", ty.code());
            } else {
                assert!(
                    done > 0 && skipped == 0,
                    "{}: {done} checked, {skipped} skipped",
                    ty.code()
                );
            }
        }
    }
}

lpg_test! {
    /// rmp #110: the `quick` tier: SF0.1 by both ingestion paths, drawn
    /// reads equal on both graphs, and the validation replay.
    group Datasets;
    fn ldbc_snb_quick_tier_matches_the_validation_file(ctx) {
        ldbc_snb(ctx, Tier::Quick);
    }
}

lpg_test! {
    /// rmp #110: the `monster` tier: SF1 by both ingestion paths and the
    /// drawn reads equal on both graphs, on persistent storage.
    group Datasets;
    fn ldbc_snb_monster_tier_is_deterministic(ctx) {
        ldbc_snb(ctx, Tier::Monster);
    }
}

/// IC9 without quantified paths and NEXT, as it was before rmp #600: a person
/// is a friend when a one-hop or a two-hop EXISTS reaches it.
const FRIENDS_BY_EXISTS: &str = "\
MATCH (person:Person {id: $personId}), (friend:Person)
WHERE friend <> person
  AND (EXISTS { (person)-[:KNOWS]->(friend) }
       OR EXISTS { (person)-[:KNOWS]->(:Person)-[:KNOWS]->(friend) })
MATCH (message:Message)-[:HAS_CREATOR]->(friend)
WHERE message.creationDate < $maxDate
RETURN friend.id AS personId, friend.firstName AS personFirstName,
       friend.lastName AS personLastName, message.id AS commentOrPostId,
       COALESCE(message.content, message.imageFile) AS commentOrPostContent,
       message.creationDate AS commentOrPostCreationDate
ORDER BY commentOrPostCreationDate DESC, commentOrPostId ASC
LIMIT 20";

lpg_test! {
    /// rmp #180, #185, #600: the friend set of IC3, IC5, IC6, IC9 and IC11
    /// (`-[:KNOWS]->{1,2}(friend)` and DISTINCT) holds each person one or
    /// two KNOWS hops away once, the only friend of a person with one KNOWS
    /// neighbour included: IC9 from `q`, who knows only `x`, returns the
    /// messages of `x` and of `w` (two hops), once each. Its rows are also
    /// those of [`FRIENDS_BY_EXISTS`], from every person.
    ///
    /// The workload (one INSERT of 6 nodes and 10 edges, then IC9) needs
    /// more than [`MIN_CAP`](crate::test_support::env::MIN_CAP), the cap
    /// of the minimal workload (one node committed and read back): at
    /// that cap the INSERT's write set spills to 9 runs and their
    /// compaction, which cannot spill, is refused with 51N72, as TS-08
    /// First come specifies (rmp #233). So the extreme caps are left out,
    /// and the cranky accountant too: the statements must succeed (TS-30
    /// Asserting and cranky wrappers).
    async fn the_snb_friend_set_holds_each_friend_once_and_a_lone_friend(ctx) {
        ctx.env()
            .suppress(Suppress::ExtremeCap)
            .suppress(Suppress::Cranky);
        let db = ctx.new_database().await;
        let s = db.session(OWNER, None, None).await.expect("a session");
        for ty in [3, 5, 6, 9, 11] {
            let text = gql(&OpType::Complex(ty).name());
            assert!(text.contains(")-[:KNOWS]->{1,2}(friend"), "IC{ty}");
        }
        // Reciprocal KNOWS edges, as the SNB converter writes them.
        query(
            &s,
            &format!(
                "USE {GRAPH} INSERT (q:Person {{id: 10}})-[:KNOWS]->(x:Person {{id: 1}}), \
                 (x)-[:KNOWS]->(q), (x)-[:KNOWS]->(w:Person {{id: 3}}), (w)-[:KNOWS]->(x), \
                 (x)-[:KNOWS]->(v:Person {{id: 4}}), (v)-[:KNOWS]->(x), \
                 (w)-[:KNOWS]->(v), (v)-[:KNOWS]->(w), \
                 (:Message {{id: 100, creationDate: 5, content: 'a'}})-[:HAS_CREATOR]->(x), \
                 (:Message {{id: 300, creationDate: 6, content: 'b'}})-[:HAS_CREATOR]->(w)"
            ),
            Parameters::new(),
        )
        .await;
        let ids = async |text: &str, person: i64| -> Vec<(i64, i64)> {
            let params = Parameters::from([
                ("personId".to_owned(), Value::Int(person)),
                ("maxDate".to_owned(), Value::Int(1000)),
            ]);
            let rows = query(&s, &format!("USE {GRAPH}\n{text}"), params).await;
            rows.iter().map(|r| (int(&r[0]), int(&r[3]))).collect()
        };
        let direct = gql(&OpType::Complex(9).name());
        assert_eq!(ids(direct, 10).await, vec![(3, 300), (1, 100)]);
        for person in [10, 1, 3, 4] {
            assert_eq!(
                ids(direct, person).await,
                ids(FRIENDS_BY_EXISTS, person).await,
                "person {person}"
            );
        }
        drop(s);
        db.close().await.expect("close");
    }
}
