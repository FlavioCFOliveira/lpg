//! The project's micro-workloads (NFR-PERF-002; rmp #53) as
//! micro-benchmarks (rmp #122): each a GQL text with its expected result,
//! run through the public API. Port of lpg's `src/lab/micro.rs`, removed
//! by rmp #122; the workloads, graphs and reference evaluations are
//! unchanged, and timing is now measured (Sprint 6's deferral, rmp #39
//! point 16, ends with the benchmark framework, sprint 10 DECISION 107).
//!
//! * **Layout** (`query.layout`, `case:L1..L4`, `start:hub|low`;
//!   `query.layout_insert`, L5): the workloads of the M-LAYOUT harness
//!   (`docs/evidence/layout-bench/results.md`, "Workloads": 1-hop OUT over
//!   all types and over type 2, 2-hop and 3-hop distinct, a single-edge
//!   insert) on a graph from its generator (200 nodes, 1 000 edges, Zipf
//!   endpoints with α = 0.8, four edge types, seed 20 261 011). Expected
//!   results come from a reference evaluation over the generator's edge
//!   list. Under `DIFFERENT EDGES` (ID086) a path never repeats an edge,
//!   so the reference counts the end nodes of trails.
//! * **SNB** (`query.snb_short`, `case:IS1..IS7`): the LDBC SNB
//!   Interactive short reads, from the Cypher reference queries of
//!   ldbc_snb_interactive_v1_impls @ `11db98c`
//!   (<https://github.com/ldbc/ldbc_snb_interactive_v1_impls>,
//!   `cypher/queries/interactive-short-{1..7}.cypher`, Copyright 2020-2025
//!   Linked Data Benchmark Council, Apache-2.0, see lpg's
//!   `LICENSE-APACHE`), in GQL over a small SNB-shaped graph. The texts are
//!   those of `src/suites/ldbc_snb/`. Two forms differ from the reference:
//!   `KNOWS` is stored in both directions, as the datasets' converter does,
//!   and followed to the right; `CASE r WHEN null …` becomes
//!   `r IS NOT NULL`. Expected results come from a reference evaluation
//!   over the graph's own data.
//!
//! One operation is one statement run to its last row. Every operation's
//! rows are compared with the reference inside the batch (a few rows of
//! scalars); a difference fails the run.

use std::collections::BTreeSet;
use std::sync::Arc;

use lpg::auth::{Action, Authoriser, BoxFuture, Object};
use lpg::{Database, Options, Parameters, Session, Value};

use super::{Bench, Cx, Done, OrFail, Params, expect_eq, fresh_dir, wrong};
use crate::feeds::synthetic::Sampler;
use crate::task::TaskError;

/// Allows every action: the micro-workloads measure statements, not
/// authorisation.
pub(super) struct AllowAll;

impl Authoriser for AllowAll {
    fn authorise<'a>(
        &'a self,
        _principal: &'a str,
        _action: Action,
        _object: &'a Object,
        _owner: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

/// The owner and principal of the micro-workloads' databases.
pub(super) const OWNER: &str = "bench";

/// Creates a database in the benchmark's `db` directory with a 64 MiB cap
/// (the laboratory's) and opens a session.
pub(super) fn open(cx: &Cx<'_>) -> Result<(Database, Session), TaskError> {
    let dir = fresh_dir(cx.env, "db")?;
    let storage = cx.env.storage.clone();
    let sink = cx.env.sink.clone();
    cx.run.block_on(async move {
        let db = Database::create(
            &dir,
            storage,
            64 << 20,
            OWNER,
            Options::new(Arc::new(AllowAll)).with_metrics(sink),
        )
        .await
        .or_fail("create")?;
        let s = db.session(OWNER, None, None).await.or_fail("session")?;
        Ok((db, s))
    })
}

/// Runs `gql` to its last row; its rows and its created-edge count.
pub(super) async fn rows(
    s: &Session,
    gql: &str,
    params: Parameters,
) -> Result<(Vec<Vec<Value>>, u64), TaskError> {
    let mut st = s.execute(gql, params).await.or_fail(gql)?;
    let mut out = Vec::new();
    while let Some(r) = st.next().await.or_fail(gql)? {
        out.push(r);
    }
    let created = st.summary().map_or(0, |m| m.counters.edges_created);
    Ok((out, created))
}

fn param(pairs: &[(&str, Value)]) -> Parameters {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

fn int(n: u64) -> Value {
    Value::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

// ---------------------------------------------------------------------
// Layout workloads.

pub(crate) const NODES: u64 = 200;
const EDGES: u64 = 1_000;
const SEED: u64 = 20_261_011;
const ZIPF_ALPHA: f64 = 0.8;

/// The generator's edges `(src, dst, type)`.
pub(crate) fn layout_edges() -> Vec<(u64, u64, u32)> {
    let mut s = Sampler::new(NODES, ZIPF_ALPHA, SEED);
    (0..EDGES).map(|_| s.edge(4)).collect()
}

/// The out-degree of every node, the hub (highest out-degree, lowest id on
/// ties) and a node of out-degree 1, as M-LAYOUT's degree-weighted and
/// uniform starts; `None` when no node has out-degree 1.
pub(crate) fn layout_starts(edges: &[(u64, u64, u32)]) -> Option<(Vec<u64>, u64, u64)> {
    let mut degree = vec![0u64; usize::try_from(NODES).unwrap_or(0)];
    for e in edges {
        degree[usize::try_from(e.0).unwrap_or(0)] += 1;
    }
    let hub = (0..NODES)
        .max_by_key(|n| (degree[*n as usize], std::cmp::Reverse(*n)))
        .unwrap_or(0);
    let low = (0..NODES).find(|n| degree[*n as usize] == 1)?;
    Some((degree, hub, low))
}

/// End nodes of the trails of `len` edges from `start` (no edge twice).
pub(crate) fn trail_ends(edges: &[(u64, u64, u32)], start: u64, len: usize) -> BTreeSet<u64> {
    fn walk(
        edges: &[(u64, u64, u32)],
        at: u64,
        left: usize,
        used: &mut Vec<usize>,
        out: &mut BTreeSet<u64>,
    ) {
        if left == 0 {
            out.insert(at);
            return;
        }
        for (i, e) in edges.iter().enumerate() {
            if e.0 == at && !used.contains(&i) {
                used.push(i);
                walk(edges, e.1, left - 1, used, out);
                used.pop();
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(edges, start, len, &mut Vec::new(), &mut out);
    out
}

/// The layout graph's INSERT statement.
fn layout_insert(edges: &[(u64, u64, u32)]) -> String {
    let mut items: Vec<String> = (0..NODES)
        .map(|n| format!("(n{n}:N {{id: {n}}})"))
        .collect();
    items.extend(
        edges
            .iter()
            .map(|(a, b, t)| format!("(n{a})-[:T{t}]->(n{b})")),
    );
    format!("INSERT {}", items.join(", "))
}

pub(crate) const L1: &str = "MATCH (a:N {id: $s})-[]->(b) RETURN COUNT(*) AS c";
pub(crate) const L2: &str = "MATCH (a:N {id: $s})-[:T2]->(b) RETURN COUNT(*) AS c";
pub(crate) const L3: &str = "MATCH (a:N {id: $s})-[]->()-[]->(c) RETURN COUNT(DISTINCT c) AS c";
pub(crate) const L4: &str =
    "MATCH (a:N {id: $s})-[]->()-[]->()-[]->(c) RETURN COUNT(DISTINCT c) AS c";
pub(crate) const L5: &str = "MATCH (a:N {id: $s}), (b:N {id: $t}) INSERT (a)-[:T0]->(b)";

// ---------------------------------------------------------------------
// LDBC SNB Interactive short reads.

struct Person {
    id: i64,
    first: &'static str,
    last: &'static str,
    gender: &'static str,
    birthday: &'static str,
    ip: &'static str,
    browser: &'static str,
    created: i64,
    city: i64,
}

struct Message {
    id: i64,
    post: bool,
    content: Option<&'static str>,
    image: Option<&'static str>,
    created: i64,
    creator: i64,
    reply_of: Option<i64>,
}

const PERSONS: [Person; 4] = [
    Person {
        id: 1,
        first: "Ana",
        last: "Silva",
        gender: "female",
        birthday: "1989-12-03",
        ip: "10.0.0.1",
        browser: "Firefox",
        created: 100,
        city: 10,
    },
    Person {
        id: 2,
        first: "Bo",
        last: "Lind",
        gender: "male",
        birthday: "1991-04-20",
        ip: "10.0.0.2",
        browser: "Chrome",
        created: 110,
        city: 11,
    },
    Person {
        id: 3,
        first: "Cy",
        last: "Ng",
        gender: "male",
        birthday: "1985-07-07",
        ip: "10.0.0.3",
        browser: "Safari",
        created: 120,
        city: 10,
    },
    Person {
        id: 4,
        first: "Di",
        last: "Roy",
        gender: "female",
        birthday: "1993-01-15",
        ip: "10.0.0.4",
        browser: "Opera",
        created: 130,
        city: 12,
    },
];
const CITIES: [i64; 3] = [10, 11, 12];
/// `(a, b, creationDate)`: an undirected friendship.
const KNOWS: [(i64, i64, i64); 4] = [(1, 2, 200), (1, 3, 210), (2, 4, 220), (3, 4, 205)];
const MESSAGES: [Message; 6] = [
    Message {
        id: 100,
        post: true,
        content: Some("first post"),
        image: None,
        created: 300,
        creator: 1,
        reply_of: None,
    },
    Message {
        id: 101,
        post: true,
        content: None,
        image: Some("photo.jpg"),
        created: 310,
        creator: 1,
        reply_of: None,
    },
    Message {
        id: 102,
        post: true,
        content: Some("bo writes"),
        image: None,
        created: 305,
        creator: 2,
        reply_of: None,
    },
    Message {
        id: 200,
        post: false,
        content: Some("reply by bo"),
        image: None,
        created: 320,
        creator: 2,
        reply_of: Some(100),
    },
    Message {
        id: 201,
        post: false,
        content: Some("reply by di"),
        image: None,
        created: 330,
        creator: 4,
        reply_of: Some(100),
    },
    Message {
        id: 202,
        post: false,
        content: Some("reply to a reply"),
        image: None,
        created: 340,
        creator: 3,
        reply_of: Some(200),
    },
];
/// `(forum id, title, moderator, posts)`.
const FORUMS: [(i64, &str, i64, &[i64]); 2] = [
    (50, "Wall of Ana", 1, &[100, 101]),
    (51, "Wall of Bo", 2, &[102]),
];

fn s(x: &str) -> Value {
    Value::string(x)
}

fn opt(x: Option<&str>) -> Value {
    x.map_or(Value::Null, s)
}

/// The INSERT statement of the SNB graph.
pub(super) fn snb_insert() -> String {
    let lit = |x: Option<&str>| x.map_or("NULL".to_string(), |v| format!("'{v}'"));
    let mut items = Vec::new();
    for c in CITIES {
        items.push(format!("(c{c}:City {{id: {c}}})"));
    }
    for p in &PERSONS {
        items.push(format!(
            "(p{}:Person {{id: {}, firstName: '{}', lastName: '{}', gender: '{}', birthday: DATE '{}', \
             locationIP: '{}', browserUsed: '{}', creationDate: {}}})",
            p.id, p.id, p.first, p.last, p.gender, p.birthday, p.ip, p.browser, p.created
        ));
        items.push(format!("(p{})-[:IS_LOCATED_IN]->(c{})", p.id, p.city));
    }
    for (a, b, d) in KNOWS {
        items.push(format!("(p{a})-[:KNOWS {{creationDate: {d}}}]->(p{b})"));
        items.push(format!("(p{b})-[:KNOWS {{creationDate: {d}}}]->(p{a})"));
    }
    for m in &MESSAGES {
        let kind = if m.post { "Post" } else { "Comment" };
        items.push(format!(
            "(m{}:Message&{kind} {{id: {}, content: {}, imageFile: {}, creationDate: {}}})",
            m.id,
            m.id,
            lit(m.content),
            lit(m.image),
            m.created
        ));
        items.push(format!("(m{})-[:HAS_CREATOR]->(p{})", m.id, m.creator));
        if let Some(r) = m.reply_of {
            items.push(format!("(m{})-[:REPLY_OF]->(m{r})", m.id));
        }
    }
    for (f, title, moderator, posts) in FORUMS {
        items.push(format!("(f{f}:Forum {{id: {f}, title: '{title}'}})"));
        items.push(format!("(f{f})-[:HAS_MODERATOR]->(p{moderator})"));
        for m in posts {
            items.push(format!("(f{f})-[:CONTAINER_OF]->(m{m})"));
        }
    }
    format!("INSERT {}", items.join(",\n       "))
}

fn person(id: i64) -> &'static Person {
    PERSONS
        .iter()
        .find(|p| p.id == id)
        .expect("the reference data names its persons")
}

fn message(id: i64) -> &'static Message {
    MESSAGES
        .iter()
        .find(|m| m.id == id)
        .expect("the reference data names its messages")
}

/// The post that message `m` is or, through its replies, answers.
fn root(mut m: &'static Message) -> &'static Message {
    while let Some(r) = m.reply_of {
        m = message(r);
    }
    m
}

fn knows(a: i64, b: i64) -> Option<i64> {
    KNOWS
        .iter()
        .find(|k| (k.0, k.1) == (a, b) || (k.0, k.1) == (b, a))
        .map(|k| k.2)
}

/// The date value of ISO text `text`, made by jiff (lpg's own date
/// library, TS-21), independently of lpg's parser.
fn date(text: &str) -> Result<Value, TaskError> {
    text.parse::<jiff::civil::Date>()
        .map(Value::Date)
        .map_err(|e| wrong(format!("reference date {text}: {e}")))
}

/// A statement of an area of `algs/gql/`: the area, GQL text, parameters,
/// reference rows (rmp #599).
pub(super) type AreaStatement = (&'static str, String, Parameters, Vec<Vec<Value>>);

/// One statement for each area of `algs/gql/`, over the SNB-shaped graph,
/// that uses several of the area's features. That of `catalog` returns no
/// rows and has no plan.
pub(super) fn area_statements() -> Vec<AreaStatement> {
    let ids: std::collections::BTreeSet<i64> = PERSONS.iter().map(|p| p.id).collect();
    // The shortest walk of 1 to 3 edges from person 1 to each person.
    let mut lengths = std::collections::BTreeMap::new();
    let mut front = std::collections::BTreeSet::from([1i64]);
    for len in 1..=3i64 {
        front = ids
            .iter()
            .copied()
            .filter(|b| front.iter().any(|a| knows(*a, *b).is_some()))
            .collect();
        for b in &front {
            lengths.entry(*b).or_insert(len);
        }
    }
    let messages = |p: i64| MESSAGES.iter().filter(move |m| m.creator == p);
    let mut creators: Vec<(i64, i64, i64)> = ids
        .iter()
        .filter_map(|p| {
            let last = messages(*p).map(|m| m.created).max()?;
            let n = i64::try_from(messages(*p).count()).unwrap_or(i64::MAX);
            Some((*p, n, last))
        })
        .collect();
    creators.sort_by_key(|(p, n, _)| (std::cmp::Reverse(*n), *p));
    let friends: Vec<Vec<Value>> = ids
        .iter()
        .filter_map(|p| {
            let n = ids
                .iter()
                .filter(|f| knows(*p, **f).is_some() && messages(**f).any(|m| m.post))
                .count();
            (n > 0).then(|| vec![Value::Int(*p), int(n as u64)])
        })
        .collect();
    let names = ids.iter().map(|p| {
        let p = person(*p);
        let full = format!("{} {}", p.first.to_uppercase(), p.last);
        let cut: String = full.chars().take(10).collect();
        vec![Value::Int(p.id), s(&cut), Value::Int(p.id % 2)]
    });
    let types = ids
        .iter()
        .map(|p| vec![Value::Int(*p), Value::Int(3 * p), s(person(*p).birthday)]);
    let lets: String = (1..=16)
        .map(|i| format!(" LET v{i} = v{} + {i}", i - 1))
        .collect();
    let any: Vec<String> = ids.iter().map(|p| format!("p.id = {p}")).collect();
    vec![
        (
            "paths",
            "MATCH p = ANY SHORTEST (a:Person {id: $personId})-[:KNOWS]->{1,3}(b:Person)\n\
             RETURN b.id AS id, PATH_LENGTH(p) AS len ORDER BY id"
                .to_owned(),
            param(&[("personId", Value::Int(1))]),
            lengths
                .into_iter()
                .map(|(b, len)| vec![Value::Int(b), Value::Int(len)])
                .collect(),
        ),
        (
            "aggregation",
            "MATCH (m:Message)-[:HAS_CREATOR]->(p:Person) LET id = p.id\n\
             RETURN id, count(*) AS n, max(m.creationDate) AS last\n\
             GROUP BY id ORDER BY count(*) DESC, id LIMIT 10"
                .to_owned(),
            Parameters::new(),
            creators
                .into_iter()
                .take(10)
                .map(|(p, n, last)| vec![Value::Int(p), Value::Int(n), Value::Int(last)])
                .collect(),
        ),
        (
            "composition",
            "MATCH (p:Person)\n\
             OPTIONAL MATCH (p)-[:KNOWS]->(f:Person)\n\
             WHERE EXISTS { MATCH (f)<-[:HAS_CREATOR]-(:Post) }\n\
             RETURN p, count(f) AS n\n\
             NEXT FILTER WHERE n > 0 RETURN p.id AS id, n ORDER BY id"
                .to_owned(),
            Parameters::new(),
            friends,
        ),
        (
            "expressions",
            "MATCH (p:Person)\n\
             LET full = UPPER(p.firstName) || ' ' || p.lastName\n\
             RETURN p.id AS id, CASE WHEN CHAR_LENGTH(full) > 10 THEN LEFT(full, 10) \
             ELSE full END AS name, MOD(p.id, 2) AS parity ORDER BY id"
                .to_owned(),
            Parameters::new(),
            names.collect(),
        ),
        (
            "types",
            "MATCH (p:Person) WHERE p.birthday IS TYPED DATE NOT NULL\n\
             RETURN p.id AS id, CAST(CAST(p.id AS DECIMAL(20, 2)) * 3 AS INT64) AS triple, \
             CAST(p.birthday AS STRING) AS born ORDER BY id"
                .to_owned(),
            Parameters::new(),
            types.collect(),
        ),
        (
            "frontend",
            format!(
                "MATCH (p:Person) WHERE {} LET v0 = p.id{lets}\n\
                 RETURN v16 AS v /* the last of the chain */ ORDER BY v",
                any.join(" OR ")
            ),
            Parameters::new(),
            // 1 + 2 + ... + 16.
            ids.iter().map(|p| vec![Value::Int(p + 136)]).collect(),
        ),
        (
            "catalog",
            "CREATE PROPERTY GRAPH IF NOT EXISTS micro_typed {\n\
             NODE TYPE P (:P {k :: INT64 NOT NULL, name :: STRING}),\n\
             NODE TYPE Q (:Q {k :: INT64}),\n\
             DIRECTED EDGE TYPE K (:P)-[:K {w :: FLOAT64}]->(:Q) }"
                .to_owned(),
            Parameters::new(),
            Vec::new(),
        ),
    ]
}

/// A short read: id, GQL text, parameters, reference rows.
pub(super) type ShortRead = (&'static str, &'static str, Parameters, Vec<Vec<Value>>);

/// Each short read.
pub(super) fn short_reads() -> Result<Vec<ShortRead>, TaskError> {
    let mut out = Vec::new();
    // IS1: profile of a person.
    let p = person(3);
    out.push((
        "IS1",
        "MATCH (n:Person {id: $personId})-[:IS_LOCATED_IN]->(p:City)\n\
         RETURN n.firstName AS firstName, n.lastName AS lastName, n.birthday AS birthday,\n\
         n.locationIP AS locationIP, n.browserUsed AS browserUsed, p.id AS cityId,\n\
         n.gender AS gender, n.creationDate AS creationDate",
        param(&[("personId", Value::Int(3))]),
        vec![vec![
            s(p.first),
            s(p.last),
            date(p.birthday)?,
            s(p.ip),
            s(p.browser),
            Value::Int(p.city),
            s(p.gender),
            Value::Int(p.created),
        ]],
    ));
    // IS2: recent messages of a person, each with the post it goes back to.
    let mut recent: Vec<&'static Message> = MESSAGES.iter().filter(|m| m.creator == 2).collect();
    recent.sort_by_key(|m| (std::cmp::Reverse(m.created), m.id));
    out.push((
        "IS2",
        "MATCH (:Person {id: $personId})<-[:HAS_CREATOR]-(message)\n\
         RETURN message, message.id AS messageId, message.creationDate AS messageCreationDate\n\
         ORDER BY messageCreationDate DESC, messageId ASC\n\
         LIMIT 10\n\
         NEXT\n\
         MATCH (message)-[:REPLY_OF]->{0,}(post:Post), (post)-[:HAS_CREATOR]->(person)\n\
         RETURN messageId, COALESCE(message.imageFile, message.content) AS messageContent,\n\
         messageCreationDate, post.id AS postId, person.id AS personId,\n\
         person.firstName AS personFirstName, person.lastName AS personLastName\n\
         ORDER BY messageCreationDate DESC, messageId ASC",
        param(&[("personId", Value::Int(2))]),
        recent
            .iter()
            .map(|m| {
                let post = root(m);
                let author = person(post.creator);
                vec![
                    Value::Int(m.id),
                    opt(m.image.or(m.content)),
                    Value::Int(m.created),
                    Value::Int(post.id),
                    Value::Int(author.id),
                    s(author.first),
                    s(author.last),
                ]
            })
            .collect(),
    ));
    // IS3: friends of a person.
    let mut friends: Vec<(i64, i64)> = PERSONS
        .iter()
        .filter_map(|f| knows(4, f.id).filter(|_| f.id != 4).map(|d| (f.id, d)))
        .collect();
    friends.sort_by_key(|(id, d)| (std::cmp::Reverse(*d), *id));
    out.push((
        "IS3",
        "MATCH (n:Person {id: $personId})-[r:KNOWS]->(friend:Person)\n\
         RETURN friend.id AS personId, friend.firstName AS firstName,\n\
         friend.lastName AS lastName, r.creationDate AS friendshipCreationDate\n\
         ORDER BY friendshipCreationDate DESC, personId ASC",
        param(&[("personId", Value::Int(4))]),
        friends
            .iter()
            .map(|(id, d)| {
                let f = person(*id);
                vec![Value::Int(f.id), s(f.first), s(f.last), Value::Int(*d)]
            })
            .collect(),
    ));
    // IS4: content of a message.
    let m = message(101);
    out.push((
        "IS4",
        "MATCH (m:Message {id: $messageId})\n\
         RETURN m.creationDate AS messageCreationDate,\n\
         COALESCE(m.content, m.imageFile) AS messageContent",
        param(&[("messageId", Value::Int(101))]),
        vec![vec![Value::Int(m.created), opt(m.content.or(m.image))]],
    ));
    // IS5: creator of a message.
    let c = person(message(202).creator);
    out.push((
        "IS5",
        "MATCH (m:Message {id: $messageId})-[:HAS_CREATOR]->(p:Person)\n\
         RETURN p.id AS personId, p.firstName AS firstName, p.lastName AS lastName",
        param(&[("messageId", Value::Int(202))]),
        vec![vec![Value::Int(c.id), s(c.first), s(c.last)]],
    ));
    // IS6: forum of a message, here a reply to a reply.
    let (fid, title, moderator, _) = FORUMS
        .iter()
        .find(|f| f.3.contains(&root(message(202)).id))
        .expect("a forum holds the post of message 202");
    let mo = person(*moderator);
    out.push((
        "IS6",
        "MATCH (m:Message {id: $messageId})-[:REPLY_OF]->{0,}(p:Post)\n\
         <-[:CONTAINER_OF]-(f:Forum)-[:HAS_MODERATOR]->(moderator:Person)\n\
         RETURN f.id AS forumId, f.title AS forumTitle, moderator.id AS moderatorId,\n\
         moderator.firstName AS moderatorFirstName, moderator.lastName AS moderatorLastName",
        param(&[("messageId", Value::Int(202))]),
        vec![vec![
            Value::Int(*fid),
            s(title),
            Value::Int(mo.id),
            s(mo.first),
            s(mo.last),
        ]],
    ));
    // IS7: replies of a message.
    let original = message(100);
    let mut replies: Vec<&Message> = MESSAGES
        .iter()
        .filter(|r| r.reply_of == Some(100))
        .collect();
    replies.sort_by_key(|r| (std::cmp::Reverse(r.created), r.creator));
    out.push((
        "IS7",
        "MATCH (m:Message {id: $messageId})<-[:REPLY_OF]-(c:Comment)-[:HAS_CREATOR]->(p:Person)\n\
         OPTIONAL MATCH (m)-[:HAS_CREATOR]->(a:Person)-[r:KNOWS]->(p)\n\
         RETURN c.id AS commentId, c.content AS commentContent,\n\
         c.creationDate AS commentCreationDate, p.id AS replyAuthorId,\n\
         p.firstName AS replyAuthorFirstName, p.lastName AS replyAuthorLastName,\n\
         r IS NOT NULL AS replyAuthorKnowsOriginalMessageAuthor\n\
         ORDER BY commentCreationDate DESC, replyAuthorId",
        param(&[("messageId", Value::Int(100))]),
        replies
            .iter()
            .map(|r| {
                let a = person(r.creator);
                vec![
                    Value::Int(r.id),
                    opt(r.content),
                    Value::Int(r.created),
                    Value::Int(a.id),
                    s(a.first),
                    s(a.last),
                    Value::Bool(knows(original.creator, a.id).is_some()),
                ]
            })
            .collect(),
    ));
    Ok(out)
}

// ---------------------------------------------------------------------
// The benchmarks.

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Layout,
    LayoutInsert,
    Snb,
}

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    let kind = match name {
        "query.layout" => Kind::Layout,
        "query.layout_insert" => Kind::LayoutInsert,
        "query.snb_short" => Kind::Snb,
        _ => return None,
    };
    Some(QueryBench::new(kind, p).map(|b| Box::new(b) as Box<dyn Bench>))
}

struct QueryBench {
    kind: Kind,
    case: &'static str,
    hub_start: bool,
    // The session goes before the database.
    session: Option<Session>,
    db: Option<Database>,
    gql: &'static str,
    params: Parameters,
    want: Vec<Vec<Value>>,
    /// L5: the out-degree of the low start before the batch.
    degree: i64,
}

impl QueryBench {
    fn new(kind: Kind, p: &mut Params) -> Result<QueryBench, String> {
        let (case, hub_start) = match kind {
            Kind::Layout => (
                p.choice("case", &["L1", "L2", "L3", "L4"], "L1")?,
                p.choice("start", &["hub", "low"], "hub")? == "hub",
            ),
            Kind::LayoutInsert => ("L5", false),
            Kind::Snb => (
                p.choice(
                    "case",
                    &["IS1", "IS2", "IS3", "IS4", "IS5", "IS6", "IS7"],
                    "IS1",
                )?,
                false,
            ),
        };
        Ok(QueryBench {
            kind,
            case,
            hub_start,
            session: None,
            db: None,
            gql: "",
            params: Parameters::new(),
            want: Vec::new(),
            degree: 0,
        })
    }

    fn session(&self) -> Result<&Session, TaskError> {
        self.session
            .as_ref()
            .ok_or_else(|| TaskError::Fatal("not prepared".into()))
    }

    fn count(rows: &[Vec<Value>]) -> Option<i64> {
        match rows {
            [r] => match r.as_slice() {
                [Value::Int(i)] => Some(*i),
                _ => None,
            },
            _ => None,
        }
    }
}

impl Drop for QueryBench {
    fn drop(&mut self) {
        drop(self.session.take());
        // The database closes when its last handle is dropped; its files
        // go with the benchmark's directory.
        drop(self.db.take());
    }
}

impl Bench for QueryBench {
    fn publish_metrics(&self) {
        super::publish_database(self.db.as_ref());
    }

    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        let (db, sess) = open(cx)?;
        let edges = layout_edges();
        let (degree, hub, low) =
            layout_starts(&edges).ok_or_else(|| wrong("no node of out-degree 1"))?;
        let check = cx.run.block_on(async {
            match self.kind {
                Kind::Layout | Kind::LayoutInsert => {
                    rows(&sess, &layout_insert(&edges), Parameters::new()).await?;
                    if self.kind == Kind::LayoutInsert {
                        self.gql = L5;
                        self.params = param(&[("s", int(low)), ("t", int(hub))]);
                        let (r, _) = rows(&sess, L1, param(&[("s", int(low))])).await?;
                        expect_eq("L1 from the low start", Self::count(&r), Some(1))?;
                        self.degree = 1;
                        return Ok(format!(
                            "L5 $s = {low}, $t = {hub}: out-degree 1 before the inserts"
                        ));
                    }
                    let start = if self.hub_start { hub } else { low };
                    let st = usize::try_from(start).unwrap_or(0);
                    let (gql, want) = match self.case {
                        "L1" => (L1, degree[st] as i64),
                        "L2" => (
                            L2,
                            edges.iter().filter(|e| e.0 == start && e.2 == 2).count() as i64,
                        ),
                        "L3" => (L3, trail_ends(&edges, start, 2).len() as i64),
                        _ => (L4, trail_ends(&edges, start, 3).len() as i64),
                    };
                    self.gql = gql;
                    self.params = param(&[("s", int(start))]);
                    self.want = vec![vec![Value::Int(want)]];
                    let (r, _) = rows(&sess, gql, self.params.clone()).await?;
                    expect_eq(self.case, &r, &self.want)?;
                    Ok(format!("{} $s = {start}: c = {want}", self.case))
                }
                Kind::Snb => {
                    rows(&sess, &snb_insert(), Parameters::new()).await?;
                    let reads = short_reads()?;
                    let (_, gql, params, want) = reads
                        .into_iter()
                        .find(|r| r.0 == self.case)
                        .ok_or_else(|| wrong("an unknown short read"))?;
                    if want.is_empty() {
                        return Err(wrong(format!("{}: an empty reference result", self.case)));
                    }
                    let (r, _) = rows(&sess, gql, params.clone()).await?;
                    expect_eq(self.case, &r, &want)?;
                    self.gql = gql;
                    self.params = params;
                    let n = want.len();
                    self.want = want;
                    Ok(format!("{}: {n} rows as the reference", self.case))
                }
            }
        })?;
        self.db = Some(db);
        self.session = Some(sess);
        Ok(check)
    }

    fn run(&mut self, cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        let sess = self.session()?;
        let (gql, kind) = (self.gql, self.kind);
        let (params, want) = (&self.params, &self.want);
        cx.run.block_on(async move {
            let mut ok = 0u64;
            for _ in 0..batch {
                let (r, created) = rows(sess, gql, params.clone()).await?;
                ok += u64::from(if kind == Kind::LayoutInsert {
                    created == 1
                } else {
                    &r == want
                });
            }
            Ok(Done {
                ops: batch,
                result: ok,
            })
        })
    }

    fn after(&mut self, cx: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        expect_eq(
            &format!("{} results equal to the reference", self.case),
            done.result,
            batch,
        )?;
        if self.kind == Kind::LayoutInsert {
            // The inserted edges are visible: L1 from the low start counts
            // them all.
            self.degree += i64::try_from(batch).unwrap_or(i64::MAX);
            let sess = self.session()?;
            let s = self.params.get("s").cloned().unwrap_or(Value::Null);
            let (r, _) = cx.run.block_on(rows(sess, L1, param(&[("s", s)])))?;
            expect_eq(
                "L1 from the low start after the inserts",
                Self::count(&r),
                Some(self.degree),
            )?;
        }
        Ok(())
    }
}
