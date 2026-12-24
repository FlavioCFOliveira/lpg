//! The plan cache (rmp #220): hits give the rows and the read set a new
//! compilation gives; any catalog change, a diverged statistic, another
//! value of a parameter the planner read, another session scope and
//! eviction make a statement compile again; hits and misses are counted.

use super::*;
use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID, TokenKind};
use crate::index::{Entity, SchemaKind};
use crate::obs::names::plan_cache::{HITS, MISSES};
use crate::obs::recording::RecordingSink;
use crate::query::exec::tests::support::{rows, rows_in, session};
use crate::query::exec::{Params, profile};
use crate::storage::FsStorage;
use crate::storage::engine::Engine;
use crate::test_support::{OWNER, graph_dir};
use crate::tx::Isolation;

/// A database whose metrics `sink` receives.
fn db() -> (tempfile::TempDir, Engine, Arc<RecordingSink>) {
    db_with_cap(32 << 20)
}

/// [`db`] with memory cap `cap`.
fn db_with_cap(cap: u64) -> (tempfile::TempDir, Engine, Arc<RecordingSink>) {
    let d = graph_dir();
    let sink = Arc::new(RecordingSink::default());
    let e = Engine::create(d.path(), Arc::new(FsStorage), cap, OWNER, sink.clone()).unwrap();
    (d, e, sink)
}

/// The hits and misses counted so far.
fn counts(sink: &RecordingSink) -> (u64, u64) {
    let m = sink.snapshot();
    (m.counter(HITS), m.counter(MISSES))
}

/// Runs `text` with `params` in a serializable transaction of its own,
/// committed; returns its rows and the transaction's read set.
fn run(e: &Engine, text: &str, params: &Params) -> (Vec<Vec<Value>>, String) {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let r = rows_in(&mut tx, text, params).unwrap_or_else(|err| panic!("{text}: {err}"));
    let reads = format!("{:?}", tx.reads.all_intervals());
    tx.commit().unwrap();
    (r, reads)
}

/// The operator names of the plan `text` runs with (PROFILE).
fn operators(e: &Engine, text: &str) -> Vec<String> {
    fn walk(d: &crate::query::plan::Description, out: &mut Vec<String>) {
        out.push(d.name.clone());
        for c in &d.children {
            walk(c, out);
        }
    }
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = profile(text, &mut tx, &session(), &Params::new()).unwrap();
    crate::query::exec::collect(&mut c, &mut tx).unwrap();
    let mut out = Vec::new();
    walk(&c.profile().expect("a profile"), &mut out);
    tx.commit().unwrap();
    out
}

fn param(name: &str, v: Value) -> Params {
    let mut p = Params::new();
    p.insert(name.to_owned(), v);
    p
}

/// rmp #220 acceptance (cache hit): a statement run again with another
/// parameter value that the planner does not read is not compiled again,
/// returns the rows a compilation returns, and leaves the same read set;
/// a statement that fails is not kept; a statement with a missing
/// parameter still fails with 42002.
#[test]
fn a_repeated_statement_is_compiled_once_and_returns_the_same_rows() {
    let (_d, e, sink) = db();
    rows(&e, "INSERT (:P {k: 1}), (:P {k: 2}), (:P {k: 2})");
    let q = "MATCH (n:P) WHERE n.k = $k RETURN n.k AS k";
    let before = counts(&sink);
    let (r1, reads1) = run(&e, q, &param("k", Value::Int(2)));
    assert_eq!(
        counts(&sink),
        (before.0, before.1 + 1),
        "the first run compiles"
    );
    let (r2, reads2) = run(&e, q, &param("k", Value::Int(2)));
    assert_eq!(
        counts(&sink),
        (before.0 + 1, before.1 + 1),
        "the second run hits"
    );
    assert_eq!(r1, r2);
    assert_eq!(r1.len(), 2);
    assert_eq!(reads1, reads2, "a hit records the compilation's reads");
    let (r3, _) = run(&e, q, &param("k", Value::Int(1)));
    assert_eq!(r3, vec![vec![Value::Int(1)]]);
    assert_eq!(counts(&sink).0, before.0 + 2);
    // The missing parameter fails as a compilation would.
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let err = rows_in(&mut tx, q, &Params::new()).unwrap_err();
    assert_eq!(err.code(), "42002");
    tx.abort();
    // A failing statement is not kept.
    let n = e.core().plans.len();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert!(rows_in(&mut tx, "MATCH (n:P) RETURN m", &Params::new()).is_err());
    tx.abort();
    assert_eq!(e.core().plans.len(), n);
}

/// rmp #220 acceptance (invalidation on index create and drop): after an
/// index on `P.k` is created and becomes ONLINE the statement compiles
/// again and seeks the index; after it is dropped it compiles again and
/// scans; the rows never change.
#[test]
fn creating_and_dropping_an_index_compiles_again() {
    let (_d, e, sink) = db();
    rows(&e, "INSERT (:P {k: 1}), (:P {k: 2}), (:Q {k: 2})");
    let q = "MATCH (n:P) WHERE n.k = 2 RETURN n.k AS k";
    let want = vec![vec![Value::Int(2)]];
    assert_eq!(run(&e, q, &Params::new()).0, want);
    let seeks = |e: &Engine| operators(e, q).iter().any(|o| o.contains("IndexSeek"));
    assert!(!seeks(&e));
    let before = counts(&sink);
    let label = e.token(TokenKind::Label, "P").unwrap();
    let key = e.token(TokenKind::PropertyKey, "k").unwrap();
    let ix = e
        .create_index(
            DEFAULT_GRAPH_ID,
            SchemaKind::Range,
            Entity::Node,
            label,
            &[key],
        )
        .unwrap();
    e.wait_index(ix).unwrap();
    assert_eq!(run(&e, q, &Params::new()).0, want);
    assert_eq!(
        counts(&sink).1,
        before.1 + 1,
        "compiled again after the create"
    );
    assert!(seeks(&e), "the new plan seeks the index");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert!(tx.drop_schema(DEFAULT_GRAPH_ID, ix).unwrap());
    tx.commit().unwrap();
    let before = counts(&sink);
    assert_eq!(run(&e, q, &Params::new()).0, want);
    assert_eq!(
        counts(&sink).1,
        before.1 + 1,
        "compiled again after the drop"
    );
    assert!(!seeks(&e));
}

/// rmp #220 acceptance (schema change): a new graph in the catalog makes
/// the statement compile again; a transaction whose snapshot does not see
/// the latest catalog change, or that wrote the catalog, compiles without
/// the cache; a session with another current graph has an entry of its
/// own.
#[test]
fn a_catalog_change_compiles_again() {
    let (_d, e, sink) = db();
    rows(&e, "INSERT (:P {k: 1})");
    let q = "MATCH (n:P) RETURN count(n) AS c";
    run(&e, q, &Params::new());
    run(&e, q, &Params::new());
    let old = e.begin(Isolation::Serializable).unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx
        .create_graph(DEFAULT_SCHEMA_ID, "g2", OWNER, None)
        .unwrap();
    tx.commit().unwrap();
    let before = counts(&sink);
    run(&e, q, &Params::new());
    assert_eq!(counts(&sink).1, before.1 + 1);
    // The older snapshot does not see the change: no lookup at all.
    let mut old = old;
    let before = counts(&sink);
    rows_in(&mut old, q, &Params::new()).unwrap();
    assert_eq!(counts(&sink), before);
    old.abort();
    // Another current graph is another entry.
    let mut s = session();
    s.current_graph = g;
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let before = counts(&sink);
    let mut c = crate::query::exec::run(q, &mut tx, &s, &Params::new()).unwrap();
    assert_eq!(
        crate::query::exec::collect(&mut c, &mut tx).unwrap(),
        vec![vec![Value::Int(0)]]
    );
    tx.commit().unwrap();
    assert_eq!(counts(&sink).1, before.1 + 1);
}

/// rmp #220 acceptance (statistics): a statement whose estimate diverges
/// by more than 0.75 compiles again; a smaller change keeps the plan.
#[test]
fn a_diverged_statistic_compiles_again() {
    let (_d, e, sink) = db();
    rows(
        &e,
        "INSERT (:P {k: 1}), (:P {k: 1}), (:P {k: 1}), (:P {k: 1})",
    );
    let q = "MATCH (n:P) RETURN count(n) AS c";
    assert_eq!(run(&e, q, &Params::new()).0, vec![vec![Value::Int(4)]]);
    rows(&e, "INSERT (:P {k: 1})");
    let before = counts(&sink);
    assert_eq!(run(&e, q, &Params::new()).0, vec![vec![Value::Int(5)]]);
    assert_eq!(
        counts(&sink),
        (before.0 + 1, before.1),
        "4 to 5 keeps the plan"
    );
    let twenty = vec!["(:P {k: 1})"; 20].join(", ");
    rows(&e, &format!("INSERT {twenty}"));
    let before = counts(&sink);
    assert_eq!(run(&e, q, &Params::new()).0, vec![vec![Value::Int(25)]]);
    assert_eq!(counts(&sink).1, before.1 + 1, "5 to 25 compiles again");
    assert!(!diverges(4.0, 5.0) && diverges(5.0, 25.0) && diverges(1.0, f64::NAN));
    assert!(!diverges(f64::NAN, f64::NAN) && !diverges(0.0, 0.0));
}

/// rmp #220 acceptance (parameter values the planner reads): a `LIMIT`
/// parameter's value sets an estimate, so another value compiles again
/// and the same value hits.
#[test]
fn a_parameter_the_planner_reads_is_part_of_the_entry() {
    let (_d, e, sink) = db();
    rows(&e, "INSERT (:P {k: 1}), (:P {k: 2}), (:P {k: 3})");
    let q = "MATCH (n:P) RETURN n.k AS k ORDER BY k LIMIT $n";
    let before = counts(&sink);
    assert_eq!(run(&e, q, &param("n", Value::Int(1))).0.len(), 1);
    assert_eq!(run(&e, q, &param("n", Value::Int(1))).0.len(), 1);
    assert_eq!(counts(&sink), (before.0 + 1, before.1 + 1));
    assert_eq!(run(&e, q, &param("n", Value::Int(2))).0.len(), 2);
    assert_eq!(counts(&sink), (before.0 + 1, before.1 + 2));
}

/// rmp #220 acceptance (eviction): the cache holds at most `CAPACITY`
/// entries and evicts the least recently used; at a small cap its entries
/// hold at most a sixteenth of the cap, the oldest evicted first.
#[test]
fn the_least_recently_used_entry_is_evicted() {
    // 1 001 entries of about 4.6 KB fit a sixteenth of 128 MiB.
    let (_d, e, sink) = db_with_cap(128 << 20);
    let text = |i: usize| format!("RETURN {i} AS x");
    for i in 0..=CAPACITY {
        run(&e, &text(i), &Params::new());
        if i == 0 {
            // Statement 1 is used again later than statement 0.
            continue;
        }
        if i == 1 {
            run(&e, &text(0), &Params::new());
        }
    }
    assert_eq!(e.core().plans.len(), CAPACITY);
    let before = counts(&sink);
    run(&e, &text(0), &Params::new());
    assert_eq!(
        counts(&sink).0,
        before.0 + 1,
        "statement 0 was used last of the first two"
    );
    let before = counts(&sink);
    run(&e, &text(1), &Params::new());
    assert_eq!(counts(&sink).1, before.1 + 1, "statement 1 was evicted");
}

/// The LDBC SNB interactive statements of the benchmark framework
/// (`tools/lpg-bench/algs/ldbc-snb/snb.tasks`, IS1 to IS7 and IC1 to IC14).
const SNB: &[&str] = &[
    "MATCH (n:Person {id: $personId})-[:IS_LOCATED_IN]->(p:City) RETURN n.firstName AS firstName, n.lastName AS lastName, n.birthday AS birthday, n.locationIP AS locationIP, n.browserUsed AS browserUsed, p.id AS cityId, n.gender AS gender, n.creationDate AS creationDate",
    "MATCH (message:Message)-[:HAS_CREATOR]->(:Person {id: $personId}) RETURN message, message.id AS messageId, message.creationDate AS messageCreationDate ORDER BY messageCreationDate DESC, messageId ASC LIMIT 10 NEXT MATCH (message)-[:REPLY_OF]->{0,}(post:Post), (post)-[:HAS_CREATOR]->(person:Person) RETURN messageId, COALESCE(message.imageFile, message.content) AS messageContent, messageCreationDate, post.id AS postId, person.id AS personId, person.firstName AS personFirstName, person.lastName AS personLastName ORDER BY messageCreationDate DESC, messageId ASC",
    "MATCH (n:Person {id: $personId})-[r:KNOWS]->(friend) RETURN friend.id AS personId, friend.firstName AS firstName, friend.lastName AS lastName, r.creationDate AS friendshipCreationDate ORDER BY friendshipCreationDate DESC, personId ASC",
    "MATCH (m:Message {id: $messageId}) RETURN m.creationDate AS messageCreationDate, COALESCE(m.content, m.imageFile) AS messageContent",
    "MATCH (m:Message {id: $messageId})-[:HAS_CREATOR]->(p) RETURN p.id AS personId, p.firstName AS firstName, p.lastName AS lastName",
    "MATCH (m:Message {id: $messageId})-[:REPLY_OF]->{0,}(p:Post), (f:Forum)-[:CONTAINER_OF]->(p), (f)-[:HAS_MODERATOR]->(moderator:Person) RETURN f.id AS forumId, f.title AS forumTitle, moderator.id AS moderatorId, moderator.firstName AS moderatorFirstName, moderator.lastName AS moderatorLastName",
    "MATCH (c:Comment)-[:REPLY_OF]->(m:Message {id: $messageId}), (c)-[:HAS_CREATOR]->(p:Person) RETURN c.id AS commentId, c.content AS commentContent, c.creationDate AS commentCreationDate, p.id AS replyAuthorId, p.firstName AS replyAuthorFirstName, p.lastName AS replyAuthorLastName, EXISTS { MATCH (m)-[:HAS_CREATOR]->(a:Person)-[:KNOWS]->(p) } AS replyAuthorKnowsOriginalMessageAuthor ORDER BY commentCreationDate DESC, replyAuthorId ASC",
    "MATCH (p:Person {id: $personId}), (friend:Person {firstName: $firstName}) WHERE friend <> p MATCH sp = ANY SHORTEST (p)-[:KNOWS]->{1,3}(friend) RETURN friend, PATH_LENGTH(sp) AS distance, friend.lastName AS friendLastName, friend.id AS friendId ORDER BY distance ASC, friendLastName ASC, friendId ASC LIMIT 20 NEXT MATCH (friend)-[:IS_LOCATED_IN]->(friendCity:City) LET friendUniversities = VALUE { MATCH (friend)-[studyAt:STUDY_AT]->(uni:University)-[:IS_LOCATED_IN]->(uniCity:City) RETURN COLLECT_LIST([uni.name, studyAt.classYear, uniCity.name]) AS unis }, friendCompanies = VALUE { MATCH (friend)-[workAt:WORK_AT]->(company:Company)-[:IS_LOCATED_IN]->(companyCountry:Country) RETURN COLLECT_LIST([company.name, workAt.workFrom, companyCountry.name]) AS companies } RETURN friendId, friendLastName, distance AS distanceFromPerson, friend.birthday AS friendBirthday, friend.creationDate AS friendCreationDate, friend.gender AS friendGender, friend.browserUsed AS friendBrowserUsed, friend.locationIP AS friendLocationIp, friend.email AS friendEmails, friend.speaks AS friendLanguages, friendCity.name AS friendCityName, friendUniversities, friendCompanies ORDER BY distanceFromPerson ASC, friendLastName ASC, friendId ASC LIMIT 20",
    "MATCH (:Person {id: $personId})-[:KNOWS]->(friend:Person), (message:Message)-[:HAS_CREATOR]->(friend) WHERE message.creationDate <= $maxDate RETURN friend.id AS personId, friend.firstName AS personFirstName, friend.lastName AS personLastName, message.id AS postOrCommentId, COALESCE(message.content, message.imageFile) AS postOrCommentContent, message.creationDate AS postOrCommentCreationDate ORDER BY postOrCommentCreationDate DESC, postOrCommentId ASC LIMIT 20",
    "MATCH (person:Person {id: $personId}), (friend:Person) WHERE friend <> person AND (EXISTS { (person)-[:KNOWS]->(friend) } OR EXISTS { (person)-[:KNOWS]->(:Person)-[:KNOWS]->(friend) }) MATCH (countryX:Country {name: $countryXName}), (countryY:Country {name: $countryYName}), (friend)-[:IS_LOCATED_IN]->(:City)-[:IS_PART_OF]->(home:Country) WHERE home <> countryX AND home <> countryY AND EXISTS { MATCH (mx:Message)-[:HAS_CREATOR]->(friend), (mx)-[:IS_LOCATED_IN]->(countryX) WHERE mx.creationDate >= $startDate AND mx.creationDate < $endDate } AND EXISTS { MATCH (my:Message)-[:HAS_CREATOR]->(friend), (my)-[:IS_LOCATED_IN]->(countryY) WHERE my.creationDate >= $startDate AND my.creationDate < $endDate } MATCH (message:Message)-[:HAS_CREATOR]->(friend), (message)-[:IS_LOCATED_IN]->(country:Country) WHERE (country = countryX OR country = countryY) AND message.creationDate >= $startDate AND message.creationDate < $endDate RETURN friend.id AS friendId, friend.firstName AS friendFirstName, friend.lastName AS friendLastName, COUNT(CASE WHEN country = countryX THEN message ELSE NULL END) AS xCount, COUNT(CASE WHEN country = countryY THEN message ELSE NULL END) AS yCount, COUNT(message) AS xyCount ORDER BY xyCount DESC, friendId ASC LIMIT 20",
    "MATCH (person:Person {id: $personId})-[:KNOWS]->(friend:Person), (post:Post)-[:HAS_CREATOR]->(friend), (post)-[:HAS_TAG]->(tag) WHERE post.creationDate >= $startDate AND post.creationDate < $endDate AND NOT EXISTS { MATCH (person)-[:KNOWS]->(f2:Person), (old:Post)-[:HAS_CREATOR]->(f2), (old)-[:HAS_TAG]->(tag) WHERE old.creationDate < $startDate } RETURN tag.name AS tagName, COUNT(DISTINCT post) AS postCount, tag.id AS tagId ORDER BY postCount DESC, tagName ASC LIMIT 10",
    "MATCH (person:Person {id: $personId}), (friend:Person) WHERE friend <> person AND (EXISTS { (person)-[:KNOWS]->(friend) } OR EXISTS { (person)-[:KNOWS]->(:Person)-[:KNOWS]->(friend) }) MATCH (forum:Forum)-[membership:HAS_MEMBER]->(friend) WHERE membership.joinDate > $minDate OPTIONAL MATCH (forum)-[:CONTAINER_OF]->(post:Post)-[:HAS_CREATOR]->(friend) RETURN forum.title AS forumName, COUNT(post) AS postCount, forum.id AS forumId ORDER BY postCount DESC, forumId ASC LIMIT 20",
    "MATCH (person:Person {id: $personId}), (friend:Person) WHERE friend <> person AND (EXISTS { (person)-[:KNOWS]->(friend) } OR EXISTS { (person)-[:KNOWS]->(:Person)-[:KNOWS]->(friend) }) MATCH (post:Post)-[:HAS_CREATOR]->(friend), (post)-[:HAS_TAG]->(known:Tag {name: $tagName}), (post)-[:HAS_TAG]->(tag:Tag) WHERE tag <> known RETURN tag.name AS tagName, COUNT(post) AS postCount ORDER BY postCount DESC, tagName ASC LIMIT 10",
    "MATCH (message:Message)-[:HAS_CREATOR]->(person:Person {id: $personId}), (liker:Person)-[lk:LIKES]->(message) WHERE NOT EXISTS { MATCH (m2:Message)-[:HAS_CREATOR]->(person), (liker)-[l2:LIKES]->(m2) WHERE l2.creationDate > lk.creationDate OR (l2.creationDate = lk.creationDate AND m2.id < message.id) } RETURN liker.id AS personId, liker.firstName AS personFirstName, liker.lastName AS personLastName, lk.creationDate AS likeCreationDate, message.id AS commentOrPostId, COALESCE(message.content, message.imageFile) AS commentOrPostContent, (CASE WHEN lk.creationDate - message.creationDate >= 0 THEN (lk.creationDate - message.creationDate) / 1000 ELSE (lk.creationDate - message.creationDate - 999) / 1000 END) / 60 AS minutesLatency, NOT EXISTS { MATCH (liker)-[:KNOWS]->(person) } AS isNew ORDER BY likeCreationDate DESC, personId ASC LIMIT 20",
    "MATCH (m:Message)-[:HAS_CREATOR]->(author:Person {id: $personId}), (comment:Comment)-[:REPLY_OF]->(m), (comment)-[:HAS_CREATOR]->(person:Person) RETURN person.id AS personId, person.firstName AS personFirstName, person.lastName AS personLastName, comment.creationDate AS commentCreationDate, comment.id AS commentId, comment.content AS commentContent ORDER BY commentCreationDate DESC, commentId ASC LIMIT 20",
    "MATCH (person:Person {id: $personId}), (friend:Person) WHERE friend <> person AND (EXISTS { (person)-[:KNOWS]->(friend) } OR EXISTS { (person)-[:KNOWS]->(:Person)-[:KNOWS]->(friend) }) MATCH (message:Message)-[:HAS_CREATOR]->(friend) WHERE message.creationDate < $maxDate RETURN friend.id AS personId, friend.firstName AS personFirstName, friend.lastName AS personLastName, message.id AS commentOrPostId, COALESCE(message.content, message.imageFile) AS commentOrPostContent, message.creationDate AS commentOrPostCreationDate ORDER BY commentOrPostCreationDate DESC, commentOrPostId ASC LIMIT 20",
    "MATCH (person:Person {id: $personId}), (friend:Person) WHERE friend <> person AND EXISTS { (person)-[:KNOWS]->(:Person)-[:KNOWS]->(friend) } AND NOT EXISTS { (friend)-[:KNOWS]->(person) } LET birthday = ZONED_DATETIME({epochMillis: friend.birthday}) FILTER (birthday.`month` = $month AND birthday.`day` >= 21) OR (birthday.`month` = (CASE WHEN $month = 12 THEN 1 ELSE $month + 1 END) AND birthday.`day` < 22) MATCH (friend)-[:IS_LOCATED_IN]->(city:City) LET postCount = VALUE { MATCH (post:Post)-[:HAS_CREATOR]->(friend) RETURN COUNT(post) AS n }, commonPostCount = VALUE { MATCH (post:Post)-[:HAS_CREATOR]->(friend) WHERE EXISTS { MATCH (post)-[:HAS_TAG]->(tag:Tag), (person)-[:HAS_INTEREST]->(tag) } RETURN COUNT(post) AS n } RETURN friend.id AS personId, friend.firstName AS personFirstName, friend.lastName AS personLastName, commonPostCount - (postCount - commonPostCount) AS commonInterestScore, friend.gender AS personGender, city.name AS personCityName ORDER BY commonInterestScore DESC, personId ASC LIMIT 10",
    "MATCH (person:Person {id: $personId}), (friend:Person) WHERE friend <> person AND (EXISTS { (person)-[:KNOWS]->(friend) } OR EXISTS { (person)-[:KNOWS]->(:Person)-[:KNOWS]->(friend) }) MATCH (friend)-[workAt:WORK_AT]->(company:Company)-[:IS_LOCATED_IN]->(:Country {name: $countryName}) WHERE workAt.workFrom < $workFromYear RETURN friend.id AS personId, friend.firstName AS personFirstName, friend.lastName AS personLastName, company.name AS organizationName, workAt.workFrom AS organizationWorkFromYear ORDER BY organizationWorkFromYear ASC, personId ASC, organizationName DESC LIMIT 10",
    "MATCH (:Person {id: $personId})-[:KNOWS]->(friend:Person), (comment:Comment)-[:HAS_CREATOR]->(friend), (comment)-[:REPLY_OF]->(:Post)-[:HAS_TAG]->(tag:Tag) WHERE EXISTS { MATCH (tag)-[:HAS_TYPE|IS_SUBCLASS_OF]->{0,}(baseTagClass:TagClass) WHERE tag.name = $tagClassName OR baseTagClass.name = $tagClassName } RETURN friend.id AS personId, friend.firstName AS personFirstName, friend.lastName AS personLastName, COLLECT_LIST(DISTINCT tag.name) AS tagNames, COUNT(DISTINCT comment) AS replyCount ORDER BY replyCount DESC, personId ASC LIMIT 20",
    "MATCH p = ANY SHORTEST (person1:Person {id: $person1Id})-[:KNOWS]->{1,}(person2:Person {id: $person2Id}) RETURN PATH_LENGTH(p) AS shortestPathLength",
    "MATCH p = ALL SHORTEST (person1:Person {id: $person1Id})-[:KNOWS]->{0,}(person2:Person {id: $person2Id}) LET personIdsInPath = VALUE { FOR x IN ELEMENTS(p) FILTER x.id IS NOT NULL RETURN COLLECT_LIST(x.id) AS ids }, pathWeight = VALUE { FOR x IN ELEMENTS(p) MATCH (a:Person {id: x.id})-[k:KNOWS]->(b:Person) FILTER EXISTS { FOR r IN ELEMENTS(p) FILTER r = k RETURN r } LET w = 2 * VALUE { MATCH (c:Comment)-[:HAS_CREATOR]->(a), (c)-[:REPLY_OF]->(:Post)-[:HAS_CREATOR]->(b) RETURN COUNT(c) AS n } + 2 * VALUE { MATCH (c:Comment)-[:HAS_CREATOR]->(b), (c)-[:REPLY_OF]->(:Post)-[:HAS_CREATOR]->(a) RETURN COUNT(c) AS n } + VALUE { MATCH (c:Comment)-[:HAS_CREATOR]->(a), (c)-[:REPLY_OF]->(:Comment)-[:HAS_CREATOR]->(b) RETURN COUNT(c) AS n } + VALUE { MATCH (c:Comment)-[:HAS_CREATOR]->(b), (c)-[:REPLY_OF]->(:Comment)-[:HAS_CREATOR]->(a) RETURN COUNT(c) AS n } RETURN COALESCE(SUM(w), 0) * 0.5E0 AS weight } RETURN personIdsInPath, pathWeight ORDER BY pathWeight DESC",
];

/// rmp #220: the memory an entry reserves covers the heap its compiled
/// statement keeps, for every LDBC SNB interactive statement, measured
/// with the counting allocator; the measured bytes are printed.
#[test]
fn an_entry_reserves_at_least_the_heap_of_its_plan() {
    let (_d, e, _) = db();
    let names = |t: &str| -> Vec<String> {
        let mut v: Vec<String> = t
            .split('$')
            .skip(1)
            .map(|r| {
                r.chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect()
            })
            .collect();
        v.sort();
        v.dedup();
        v
    };
    for text in SNB {
        let mut p = Params::new();
        for n in names(text) {
            p.insert(n, Value::Int(1));
        }
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let heap = crate::query::exec::compiled_heap(text, &mut tx, &session(), &p);
        tx.abort();
        let charged = ENTRY_BYTES + PLAN_BYTES_PER_TEXT_BYTE * text.len() as u64;
        println!(
            "PLAN-HEAP text={} heap={heap} charged={charged}",
            text.len()
        );
        assert!(charged >= heap, "{heap} > {charged}: {text}");
    }
}

/// rmp #220: at a 1 MiB cap the entries hold at most 64 KiB: a few
/// statements are kept, the oldest evicted, and a statement whose entry
/// alone exceeds the share is not kept.
#[test]
fn the_entries_hold_at_most_a_sixteenth_of_the_cap() {
    let (_d, e, sink) = db_with_cap(1 << 20);
    for i in 0..40 {
        run(&e, &format!("RETURN {i} AS x"), &Params::new());
    }
    let n = e.core().plans.len();
    assert!(
        n > 0 && n * 4096 <= (1 << 20) / BUDGET_SHARE as usize,
        "{n} entries"
    );
    let before = counts(&sink);
    run(&e, "RETURN 39 AS x", &Params::new());
    assert_eq!(counts(&sink).0, before.0 + 1, "the newest is kept");
    let long = format!("RETURN '{}' AS x", "y".repeat(4096));
    run(&e, &long, &Params::new());
    let before = counts(&sink);
    run(&e, &long, &Params::new());
    assert_eq!(counts(&sink).1, before.1 + 1, "too large to keep");
}

/// rmp #244: a reservation that frames alone cannot cover still gets the
/// memory cached plans give back (`Pool::set_reclaim`), so the pool's
/// fail-fast check refuses only what neither can cover; such a refusal
/// drops no cached page.
#[test]
fn a_reservation_gets_the_memory_of_cached_plans_before_it_is_refused() {
    use crate::storage::page::PAGE_BYTES;
    let (_d, e, _) = db_with_cap(4 << 20);
    for i in 0..30 {
        run(&e, &format!("RETURN {i} AS x"), &Params::new());
    }
    let plans = e.core().plans.len();
    assert!(plans > 1, "{plans}");
    let pool = e.pool();
    let at_floor = |used: u64| {
        (e.accountant().cap() - used)
            + pool.buffer_frames().saturating_sub(pool.floor_frames()) * PAGE_BYTES
    };
    // One byte more than the free bytes and the frames give.
    let r = pool.reserve(at_floor(e.accountant().used()) + 1).unwrap();
    assert!(e.core().plans.len() < plans);
    drop(r);
    // More than the whole cap: refused, every plan dropped as before, no
    // frame given back.
    let buffers = pool.buffer_frames();
    assert!(pool.reserve(e.accountant().cap() + 1).is_err());
    assert_eq!(e.core().plans.len(), 0);
    assert_eq!(pool.buffer_frames(), buffers);
}

/// A thread that panicked with the cache locked may have left it half
/// changed: the next use finds it empty and usable, its memory released.
#[cfg(not(any(loom, shuttle)))]
#[test]
fn a_poisoned_cache_starts_empty_again() {
    const TEXT: &str = "RETURN 1 AS x";
    let (_d, e, sink) = db();
    let (want, _) = run(&e, TEXT, &Params::new());
    let plans = &e.core().plans;
    assert_eq!(plans.len(), 1);
    let kept = e.core().accountant.guarded();
    let poisoned = std::thread::scope(|s| {
        s.spawn(|| {
            let _g = plans.lru.lock().unwrap();
            panic!("a test panic with the cache locked");
        })
        .join()
    });
    assert!(poisoned.is_err() && plans.lru.is_poisoned());
    assert_eq!(plans.len(), 0);
    assert!(!plans.lru.is_poisoned());
    assert!(
        e.core().accountant.guarded() < kept,
        "its memory is released"
    );
    let (_, misses) = counts(&sink);
    assert_eq!(run(&e, TEXT, &Params::new()).0, want);
    assert_eq!(counts(&sink).1, misses + 1, "compiled again");
    assert_eq!(plans.len(), 1);
}

/// A list of the integers below `n`, as parameter `p`.
fn ints(n: i64) -> Params {
    param("p", Value::List((0..n).map(Value::Int).collect()))
}

/// The owners of the list in parameter `p`.
fn owners(p: &Params) -> usize {
    let Value::List(l) = &p["p"] else {
        panic!("a list")
    };
    Arc::strong_count(l)
}

/// The bytes the entries of `e` reserved, by the cache's own count.
fn kept(e: &Engine) -> u64 {
    e.core().plans.lru().bytes
}

/// rmp #415 (FR-LIM-003): a parameter value the planner read is charged
/// with the entry that keeps it. One past the cache's share is not kept,
/// and evicts nothing; evicting and replacing an entry release exactly what
/// it reserved, also when two entries share a value.
#[test]
fn the_parameter_values_of_an_entry_are_charged() {
    let (_d, e, sink) = db();
    // The planner reads the list for its number of elements.
    let q = "FOR i IN $p RETURN i LIMIT 1";
    let other = "FOR i IN $p RETURN i LIMIT 2";
    let plans = &e.core().plans;
    let used = || e.core().accountant.used();
    let clear = || while plans.evict_one() {};
    // The pages the statements read stay in the pool from here on.
    run(&e, q, &ints(1));
    clear();
    let level = used();
    assert_eq!(kept(&e), 0);

    let one = ints(1);
    run(&e, q, &one);
    let least = kept(&e);
    assert_eq!((plans.len(), owners(&one)), (1, 2), "a small one is kept");
    assert_eq!(used(), level + least);

    // Too large for the share: the other entry stays.
    let large = ints(1_000_000);
    let before = counts(&sink);
    assert_eq!(run(&e, other, &large).0.len(), 2);
    assert_eq!(run(&e, other, &large).0.len(), 2);
    assert_eq!(counts(&sink), (before.0, before.1 + 2), "compiled twice");
    assert_eq!(owners(&large), 1, "a large one is not kept");
    assert_eq!((plans.len(), kept(&e)), (1, least));
    assert_eq!(used(), level + least);

    // Replaced by a value of 999 elements more, 24 bytes each.
    let many = ints(1_000);
    run(&e, q, &many);
    assert_eq!((owners(&one), owners(&many)), (1, 2));
    let entry = least + 999 * 24;
    assert_eq!((plans.len(), kept(&e)), (1, entry));
    assert_eq!(used(), level + entry);

    // Two entries that share a value are each charged for it, and each
    // gives back its own.
    run(&e, other, &many);
    assert_eq!((plans.len(), owners(&many)), (2, 3));
    assert_eq!(kept(&e), 2 * entry);
    assert_eq!(used(), level + 2 * entry);
    assert!(plans.evict_one());
    assert_eq!((kept(&e), owners(&many)), (entry, 2));
    assert_eq!(used(), level + entry);
    clear();
    assert_eq!((kept(&e), owners(&many)), (0, 1));
    assert_eq!(used(), level);
}

/// rmp #415: a statement whose parameter value the cap has no room for runs,
/// only uncached.
#[test]
fn a_refused_parameter_value_leaves_the_statement_running() {
    let (_d, e, _sink) = db();
    let q = "FOR i IN $p RETURN i LIMIT 1";
    let plans = &e.core().plans;
    // 1.2 MB, below the cache's share of 2 MiB.
    let p = ints(50_000);
    run(&e, q, &p);
    assert_eq!((plans.len(), owners(&p)), (1, 2), "kept with room");
    while plans.evict_one() {}

    // All of the memory but 512 KiB.
    let mut taken = Vec::new();
    while let Ok(r) = e.core().pool.reserve(64 << 10) {
        taken.push(r);
    }
    taken.truncate(taken.len() - 8);
    assert_eq!(run(&e, q, &p).0, vec![vec![Value::Int(0)]]);
    assert_eq!((plans.len(), kept(&e), owners(&p)), (0, 0, 1));
    drop(taken);
    run(&e, q, &p);
    assert_eq!((plans.len(), owners(&p)), (1, 2), "kept with room again");
}
