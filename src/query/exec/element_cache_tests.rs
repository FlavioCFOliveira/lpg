//! Tests of the element record cache of read statements (rmp #168):
//! a read statement returns what the uncached path returns, and reads each
//! element's record once per row however many of its properties and
//! labels the row reads.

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

/// rmp #168: the cache keeps a record of up to `MAX_RECORD_BYTES` and
/// never a larger one, so what it holds uncharged stays bounded by
/// `SIZE * MAX_RECORD_BYTES` whatever the size of the properties read.
#[test]
fn the_cache_keeps_no_record_larger_than_its_bound() {
    use super::{ElementCache, ElementRecord};
    let node = |text_len: usize| {
        ElementRecord::Node((
            vec![1],
            vec![(7, Value::String("x".repeat(text_len).into()))],
        ))
    };
    let mut c = ElementCache::default();
    // Labels 8 + key 8 + value 24 + 16 + text: 56 bytes plus the text.
    let fits = ElementCache::MAX_RECORD_BYTES - 56;
    c.insert(true, 1, node(fits));
    assert!(
        c.find(true, 1).is_some(),
        "a record of exactly the bound is kept"
    );
    c.insert(true, 2, node(fits + 1));
    assert!(
        c.find(true, 2).is_none(),
        "a record over the bound is not kept"
    );
    for id in 10..30 {
        c.insert(true, id, node(fits));
    }
    assert_eq!(c.entries.len(), ElementCache::SIZE);
}
