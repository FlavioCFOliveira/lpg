//! Tests of the element record cache of read statements (rmp #168,
//! #181): a read statement returns what the uncached path returns, reads
//! each element's record once per row however many of its properties and
//! labels the row reads and however many operators read them, and the
//! cache is bounded and charged.

use super::tests::support::{rows, session};
use super::{Params, collect, profile};
use crate::query::plan::Description;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::Value;

/// Inserts `n` chains `(:S {a, b, c})-[:T {w}]->(:M {x, y})`, with every
/// tenth `M` also labelled `X` (a node with two labels).
fn chains(e: &crate::storage::engine::Engine, n: i64) {
    let mut text = String::from("INSERT ");
    for i in 0..n {
        if i > 0 {
            text.push_str(", ");
        }
        let extra = if i % 10 == 0 { "&X" } else { "" };
        text.push_str(&format!(
            "(:S {{a: {i}, b: 'b{i}', c: {}}})-[:T {{w: {}}}]->(:M{extra} {{x: {}, y: 'y{i}'}})",
            i % 7,
            i * 3,
            i % 5
        ));
    }
    rows(e, &text);
}

/// rmp #168: a read statement (cached records) returns the same rows as
/// the same match in a write statement (no cache), with more elements per
/// row and more rows than the cache holds, node and edge properties, label
/// tests, and properties that are absent.
#[test]
fn a_read_statement_returns_what_the_uncached_path_returns() {
    let (_d, e) = db();
    chains(&e, 300);
    let body = "MATCH (s:S)-[t:T]->(m:M), (o:S) WHERE o.a = s.c AND m.x <= 3";
    let items = "s.a AS a, s.b AS b, s.c AS c, t.w AS w, m.x AS x, m.y AS y, \
                 o.a AS oa, o.b AS ob, m.absent AS z, t.absent AS tz";
    let read = rows(&e, &format!("{body} RETURN {items}"));
    // The same match and items in a statement that writes: its kind is
    // not Read, so its property reads take the uncached path.
    let write = rows(&e, &format!("{body} INSERT (:Z) RETURN {items}"));
    assert!(read.len() > 100, "{} rows", read.len());
    let mut r = read.clone();
    let mut w = write.clone();
    let key = |row: &Vec<Value>| format!("{row:?}");
    r.sort_by_key(key);
    w.sort_by_key(key);
    assert_eq!(r, w);
    assert!(
        read.iter()
            .all(|row| row[8] == Value::Null && row[9] == Value::Null)
    );
}

/// rmp #168: a projection that reads seven properties of each row's two
/// nodes reads each node's record at most once per row.
#[test]
fn a_row_reads_each_element_record_once() {
    let (_d, e) = db();
    chains(&e, 200);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = profile(
        "MATCH (s:S)-[t:T]->(m:M) \
         RETURN s.a AS a, s.b AS b, s.c AS c, m.x AS x, m.y AS y, m.x + s.a AS xa",
        &mut tx,
        &session(),
        &Params::new(),
    )
    .unwrap();
    let r = collect(&mut c, &mut tx).unwrap();
    assert_eq!(r.len(), 200);
    let d = c.profile().unwrap();
    fn find<'a>(d: &'a Description, name: &str) -> Option<&'a Description> {
        if d.name == name {
            return Some(d);
        }
        d.children.iter().find_map(|c| find(c, name))
    }
    let projection = find(&d, "Projection")
        .expect("a Projection")
        .profile
        .unwrap();
    // Seven property reads per row of two nodes: without the cache 1 400
    // record reads, with it at most one per node and row (the label
    // filter may already have read `m`).
    assert!(projection.entries_read <= 400, "{d:#?}");
}

/// rmp #181: the filters and the projection on the same node, over
/// batches of more rows than the eight records of the rmp #168 cache,
/// read each node's record once in total, not once per operator.
#[test]
fn consecutive_operators_read_each_record_once_per_row() {
    let (_d, e) = db();
    chains(&e, 300);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = profile(
        "MATCH (s:S)-[t:T]->(m:M) WHERE m.x <= 3 RETURN m.y AS y, m.x AS x",
        &mut tx,
        &session(),
        &Params::new(),
    )
    .unwrap();
    let r = collect(&mut c, &mut tx).unwrap();
    assert_eq!(r.len(), 240);
    let d = c.profile().unwrap();
    fn walk<'a>(d: &'a Description, out: &mut Vec<&'a Description>) {
        out.push(d);
        d.children.iter().for_each(|c| walk(c, out));
    }
    let mut nodes = Vec::new();
    walk(&d, &mut nodes);
    // The slot of `m`, from the filter on its property `x` (the label
    // scan of `M` needs no label filter, rmp #188).
    let slot = nodes
        .iter()
        .find(|n| n.name == "Filter" && n.details.contains("name: \"x\""))
        .and_then(|n| n.details.split("Slot(").nth(1))
        .and_then(|t| t.split(')').next())
        .map(|t| format!("Slot({t})"))
        .expect("a filter on m.x");
    // The operators that read `m`'s record: the filters on it and the
    // projection, which reads only `m`.
    let readers: Vec<&&Description> = nodes
        .iter()
        .filter(|n| (n.name == "Filter" && n.details.contains(&slot)) || n.name == "Projection")
        .collect();
    assert!(readers.len() >= 2, "{d:#?}");
    let entries: u64 = readers
        .iter()
        .map(|n| n.profile.unwrap().entries_read)
        .sum();
    // One record read of each of the 300 `M` nodes (one entry each), plus
    // the end of the scan; without a batch-sized cache each operator read
    // it again (841 entries with the label filter of the plan before rmp
    // #188, 540 without it).
    assert!(entries <= 330, "{entries} entries: {d:#?}");
}

/// rmp #181: the cache keeps at most `SIZE` records and none larger than
/// `MAX_RECORD_BYTES`, oldest dropped first; every record kept is charged
/// to its workspace; when the workspace cannot grow it drops the oldest
/// records to make room and never fails; and the charge per entry covers
/// the map's and the queue's slots.
#[test]
fn the_cache_is_bounded_and_charged() {
    use super::spill_tests::state;
    use super::{Cx, ElementCache, ElementRecord};
    // Labels 8 + the encoded properties (header, key, length, text).
    let node = |text_len: usize| {
        let mut v = Vec::new();
        crate::types::record::encode(
            &[1],
            &[(7, Value::String("x".repeat(text_len).into()))],
            &mut v,
        )
        .unwrap();
        ElementRecord::Node(crate::storage::graph::NodeBytes::new(v).unwrap())
    };
    // From 256 bytes of text on, the length takes 2 bytes.
    let over = ElementCache::record_bytes(&node(256)) - 256;
    let slot = std::mem::size_of::<((bool, u64), (ElementRecord, u64))>() + 1;
    let key = std::mem::size_of::<(bool, u64)>();
    // The map's buckets: a power of two at a load of at most 7/8, so at
    // most 16/7 slots per entry; the queue at most two keys per entry.
    assert!(
        ElementCache::ENTRY_BYTES >= 16 * slot / 7 + 2 * key,
        "slot {slot}, key {key}"
    );
    let (_d, e) = db();
    // A quota that holds `SIZE` small records whatever the test cap.
    *e.core().spill_quota_override.lock().unwrap() = Some(4 << 20);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut st = state(None);
    let mut cx = Cx {
        tx: &mut tx,
        st: &mut st,
    };
    let mut c = ElementCache::default();
    let fits = ElementCache::MAX_RECORD_BYTES - over;
    c.insert(&mut cx, true, 1, node(fits)).unwrap();
    assert!(c.get(true, 1).is_some(), "a record of the bound is kept");
    c.insert(&mut cx, true, 2, node(fits + 1)).unwrap();
    assert!(c.get(true, 2).is_none(), "a record over the bound is not");
    let n = ElementCache::SIZE as u64 + 100;
    for id in 10..10 + n {
        c.insert(&mut cx, true, id, node(8)).unwrap();
    }
    assert_eq!(c.len(), ElementCache::SIZE);
    assert!(c.get(true, 10 + n - 1).is_some(), "the newest is kept");
    assert!(c.get(true, 10).is_none(), "the oldest is dropped");
    let small = (ElementCache::record_bytes(&node(8)) + ElementCache::ENTRY_BYTES) as u64;
    assert!(c.reserved() >= ElementCache::SIZE as u64 * small);
    drop(c);
    // A quota of 16 KiB: the cache keeps what fits and drops the rest.
    *e.core().spill_quota_override.lock().unwrap() = Some(16 << 10);
    let mut c = ElementCache::default();
    for id in 0..100 {
        c.insert(&mut cx, false, id, node(1000)).unwrap();
    }
    assert!(c.reserved() <= 16 << 10, "{}", c.reserved());
    assert!(c.len() >= 10, "{} records kept", c.len());
    assert!(c.get(false, 99).is_some() && c.get(false, 0).is_none());
}

/// rmp #243: a node record whose property bytes are malformed (a string
/// that is not UTF-8) fails, as corruption, a read statement whose label
/// test rejects the node and reads none of its properties, as it did when
/// a label test decoded the whole record; a statement that writes (no
/// cache) fails the same way.
#[test]
fn a_malformed_property_fails_a_label_test_that_rejects_the_node() {
    use super::tests::support::rows_in;
    use crate::catalog::DEFAULT_GRAPH_ID;
    use crate::storage::graph::element_key;
    let (_d, e) = db();
    rows(&e, "INSERT (:S)-[:T]->(:A {p: 'x'})");
    let Value::Node(id) = rows(&e, "MATCH (n:A) RETURN n")[0][0] else {
        panic!("a node");
    };
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let mut v = tx.get(g.nodes, &element_key(id)).unwrap().unwrap();
    assert_eq!(v.last(), Some(&b'x'));
    *v.last_mut().unwrap() = 0xFF;
    assert!(crate::types::record::decode(&v).is_none());
    tx.put(g.nodes, &element_key(id), &v).unwrap();
    tx.commit().unwrap();
    for text in [
        "MATCH (:S)-[:T]->(m:!A) RETURN count(*) AS c",
        "MATCH (:S)-[:T]->(m:!A) INSERT (:Z) RETURN count(*) AS c",
    ] {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let err = rows_in(&mut tx, text, &Params::new()).expect_err(text);
        assert!(
            err.to_string().contains("malformed node record"),
            "{text}: {err}"
        );
    }
}
