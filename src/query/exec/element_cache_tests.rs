//! Tests of the element record cache of read statements (rmp #168,
//! #181): a read statement returns what the uncached path returns, reads
//! each element's record once per row however many of its properties and
//! labels the row reads and however many operators read them, and the
//! cache is bounded and charged.

use rand::RngExt;
use rand::seq::IndexedRandom;

use super::label_sets::{BLOCK, NO_LABEL, TUNED};
use super::spill_tests::state;
use super::tests::support::{rows, session};
use super::{Cx, ElementCache, ElementRecord, Kept, Params, collect, profile, run};
use crate::query::plan::Description;
use crate::test_support::lpg_test;
use crate::tx::Isolation;
use crate::tx::tests::{db, db_with_cap};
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
    // The encoded record: its labels, then the property (header, key,
    // length, text).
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
    let slot = std::mem::size_of::<((bool, u64), u64)>() + 1;
    let kept = std::mem::size_of::<Kept>();
    // The map's buckets: a power of two at a load of at most 7/8, so at
    // most 16/7 slots per entry; the queue at most two records per entry.
    // When the queue doubles, at a power of two of entries, the old buffer is
    // there too, and the map has two slots per entry.
    assert!(
        ElementCache::ENTRY_BYTES >= (16 * slot / 7 + 2 * kept).max(2 * slot + 3 * kept),
        "slot {slot}, record {kept}"
    );
    // rmp #680: 16 bytes besides the record itself.
    assert_eq!(kept, std::mem::size_of::<ElementRecord>() + 16);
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
    c.insert(&mut cx, true, 1, node(fits), NO_LABEL).unwrap();
    assert!(
        c.get(true, 1, NO_LABEL).is_some(),
        "a record of the bound is kept"
    );
    c.insert(&mut cx, true, 2, node(fits + 1), NO_LABEL)
        .unwrap();
    assert!(
        c.get(true, 2, NO_LABEL).is_none(),
        "a record over the bound is not"
    );
    let n = ElementCache::SIZE as u64 + 100;
    for id in 10..10 + n {
        c.insert(&mut cx, true, id, node(8), NO_LABEL).unwrap();
    }
    assert_eq!(c.len(), ElementCache::SIZE);
    assert!(
        c.get(true, 10 + n - 1, NO_LABEL).is_some(),
        "the newest is kept"
    );
    assert!(c.get(true, 10, NO_LABEL).is_none(), "the oldest is dropped");
    let small = (ElementCache::record_bytes(&node(8)) + ElementCache::ENTRY_BYTES) as u64;
    assert!(c.reserved() >= ElementCache::SIZE as u64 * small);
    drop(c);
    // A quota of 16 KiB: the cache keeps what fits and drops the rest.
    *e.core().spill_quota_override.lock().unwrap() = Some(16 << 10);
    let mut c = ElementCache::default();
    for id in 0..100 {
        c.insert(&mut cx, false, id, node(1000), NO_LABEL).unwrap();
    }
    assert!(c.reserved() <= 16 << 10, "{}", c.reserved());
    assert!(c.len() >= 10, "{} records kept", c.len());
    assert!(c.get(false, 99, NO_LABEL).is_some() && c.get(false, 0, NO_LABEL).is_none());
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

/// rmp #670: a node record whose label bytes are malformed (the second label
/// repeats the first) fails a read statement that reads only a property of
/// the node, with the error of a label test: the labels are decoded when
/// they are asked for, and checked when the record is read.
#[test]
fn malformed_label_bytes_fail_a_property_read() {
    use super::tests::support::rows_in;
    use crate::catalog::DEFAULT_GRAPH_ID;
    use crate::storage::graph::element_key;
    let (_d, e) = db();
    rows(&e, "INSERT (:S)-[:T]->(:A&B {p: 'x'})");
    let Value::Node(id) = rows(&e, "MATCH (n:A) RETURN n")[0][0] else {
        panic!("a node");
    };
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let mut v = tx.get(g.nodes, &element_key(id)).unwrap().unwrap();
    // Two labels: their number, the first, and the difference to it.
    assert_eq!(v[0], 2);
    assert!(v[1] < 0x80 && v[2] > 0);
    v[2] = 0;
    assert!(crate::types::record::decode(&v).is_none());
    tx.put(g.nodes, &element_key(id), &v).unwrap();
    tx.commit().unwrap();
    for text in [
        "MATCH (:S)-[:T]->(m) RETURN m.p AS p",
        "MATCH (:S)-[:T]->(m) WHERE m IS LABELED A RETURN 1 AS p",
    ] {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let err = rows_in(&mut tx, text, &Params::new()).expect_err(text);
        assert!(
            err.to_string().contains("malformed node record"),
            "{text}: {err}"
        );
    }
}

lpg_test! {
    /// rmp #670: random insertions and look-ups of nodes and edges with one
    /// identifier against a model, a queue of the records kept: the cache
    /// returns the record of that element or none, keeps the newest records
    /// that its quota holds, and charges what it holds.
    fn the_cache_keeps_the_newest_records_of_a_model(ctx) {
        use rand::RngExt;
        let mut rng = ctx.stream("records");
        let (_d, e) = db();
        let mut dropped = 0;
        for quota in [16 << 10, 64 << 10, 4 << 20] {
            *e.core().spill_quota_override.lock().unwrap() = Some(quota);
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            let mut st = state(None);
            let mut cx = Cx {
                tx: &mut tx,
                st: &mut st,
            };
            let mut c = ElementCache::default();
            let mut model = std::collections::VecDeque::<((bool, u64), i64, u64)>::new();
            for step in 0..6000i64 {
                let key = (rng.random_bool(0.5), rng.random_range(0..6000u64));
                let found = c.get(key.0, key.1, NO_LABEL).map(|r| match r {
                    ElementRecord::Node(n) => (true, n.property(7)),
                    ElementRecord::Edge(e) => (false, Some(e.props[0].1.clone())),
                    ElementRecord::Missing => panic!("not inserted"),
                });
                let kept = model.iter().find(|m| m.0 == key);
                assert_eq!(
                    found,
                    kept.map(|m| (key.0, Some(Value::Int(m.1)))),
                    "step {step}, {key:?}"
                );
                if kept.is_some() {
                    continue;
                }
                let text = Value::String("x".repeat(rng.random_range(0..600)).into());
                let props = vec![(7, Value::Int(step)), (9, text)];
                let rec = if key.0 {
                    let mut v = Vec::new();
                    crate::types::record::encode(&[1], &props, &mut v).unwrap();
                    ElementRecord::Node(crate::storage::graph::NodeBytes::new(v).unwrap())
                } else {
                    ElementRecord::Edge(crate::storage::graph::EdgeRecord {
                        src: 1,
                        dst: 2,
                        ty: 3,
                        directed: true,
                        props,
                    })
                };
                let bytes = (ElementCache::record_bytes(&rec) + ElementCache::ENTRY_BYTES) as u64;
                c.insert(&mut cx, key.0, key.1, rec, NO_LABEL).unwrap();
                model.push_back((key, step, bytes));
                while model.len() > c.len() {
                    model.pop_front();
                    dropped += 1;
                }
                assert_eq!(model.len(), c.len(), "step {step}");
                let held: u64 = model.iter().map(|m| m.2).sum();
                assert!(held <= c.reserved(), "step {step}: {held} bytes held");
            }
            assert!(c.evict(&mut cx).unwrap() && c.empty() && c.len() == 0);
        }
        assert!(dropped > 1000, "{dropped}");
    }
}

/// A node record without labels and with one property.
fn small(i: i64) -> ElementRecord {
    let mut v = Vec::new();
    crate::types::record::encode(&[], &[(7, Value::Int(i))], &mut v).unwrap();
    ElementRecord::Node(crate::storage::graph::NodeBytes::new(v).unwrap())
}

/// Asks `c` for node `id`, and reads it when it is not kept; whether it was.
fn ask(c: &mut ElementCache, cx: &mut Cx<'_>, id: u64) -> bool {
    if c.get(true, id, NO_LABEL).is_some() {
        return true;
    }
    c.insert(cx, true, id, small(id as i64), NO_LABEL).unwrap();
    false
}

/// rmp #682: the limit doubles when records come back in the older half of a
/// full cache, one in [`ElementCache::GROWS`] of the limit within as many
/// insertions, and for no other reason.
#[test]
fn the_cache_grows_when_its_oldest_records_come_back() {
    const N: u64 = 64;
    let few = N / ElementCache::GROWS as u64;
    let (_d, e) = db();
    *e.core().spill_quota_override.lock().unwrap() = Some(8 << 20);
    TUNED.set(Some((u32::MAX, N as usize)));
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut st = state(None);
    let mut cx = Cx {
        tx: &mut tx,
        st: &mut st,
    };
    // Full, with the nodes 0 to N - 1; the older half is 0 to N / 2 - 1.
    let full = |cx: &mut Cx<'_>| {
        let mut c = ElementCache::default();
        (0..N).for_each(|id| assert!(!ask(&mut c, cx, id)));
        c
    };
    let after = |c: &mut ElementCache, cx: &mut Cx<'_>| {
        assert!(!ask(c, cx, 1 << 20));
        (c.doublings(), c.len() as u64)
    };

    // Each record read once.
    let mut c = full(&mut cx);
    (N..50 * N).for_each(|id| assert!(!ask(&mut c, &mut cx, id)));
    assert_eq!((c.doublings(), c.len() as u64), (0, N));

    // The newer half, as the operators of one batch read it.
    let mut c = full(&mut cx);
    (N / 2..N).for_each(|id| assert!(ask(&mut c, &mut cx, id)));
    assert_eq!(after(&mut c, &mut cx), (0, N));

    // Enough of the older half; one less; and one of them many times.
    let mut c = full(&mut cx);
    (N / 2 - few..N / 2).for_each(|id| assert!(ask(&mut c, &mut cx, id)));
    assert_eq!(after(&mut c, &mut cx), (1, N + 1));
    // The larger one starts to count again.
    (N..2 * N - 1).for_each(|id| assert!(!ask(&mut c, &mut cx, id)));
    (0..2 * few - 1).for_each(|id| assert!(ask(&mut c, &mut cx, id)));
    assert!(!ask(&mut c, &mut cx, 1 << 21));
    assert_eq!((c.doublings(), c.len() as u64), (1, 2 * N));
    let mut c = full(&mut cx);
    (0..few - 1).for_each(|id| assert!(ask(&mut c, &mut cx, id)));
    (0..100).for_each(|_| assert!(ask(&mut c, &mut cx, 1)));
    assert_eq!(after(&mut c, &mut cx), (0, N));

    // Any record before the cache is full.
    let mut c = ElementCache::default();
    (0..N - 1).for_each(|id| assert!(!ask(&mut c, &mut cx, id)));
    (0..N - 1).for_each(|id| assert!(ask(&mut c, &mut cx, id)));
    assert!(!ask(&mut c, &mut cx, N - 1));
    assert_eq!(after(&mut c, &mut cx), (0, N));

    // Too few in each period of N insertions, enough in all of them.
    let mut c = full(&mut cx);
    for id in N..20 * N {
        assert!(!ask(&mut c, &mut cx, id));
        if id % (N / 2) == 0 {
            assert!(ask(&mut c, &mut cx, id - N + 1));
        }
    }
    assert_eq!(c.doublings(), 0);

    // While memory is short.
    let mut c = full(&mut cx);
    (0..N / 2).for_each(|id| assert!(ask(&mut c, &mut cx, id)));
    cx.tx.memory_limit = Some(8 << 20);
    let other = |cx: &Cx<'_>, n: i64| {
        let c = &cx.tx.operator_bytes;
        c.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
    };
    other(&cx, 5 << 20);
    assert_eq!(after(&mut c, &mut cx), (0, N));
    other(&cx, -(5 << 20));
    cx.tx.memory_limit = None;

    // Records that come back until all are kept, and not beyond. Emptied, the
    // cache starts again.
    let mut c = full(&mut cx);
    let mut read = 0;
    for i in 0..100 * N {
        read += u64::from(!ask(&mut c, &mut cx, i * 7919 % 1009 * i % (6 * N)));
    }
    assert_eq!(c.doublings(), 3);
    assert!(c.len() as u64 <= 6 * N && read < 20 * N, "{read} reads");
    let bytes = (ElementCache::record_bytes(&small(1)) + ElementCache::ENTRY_BYTES) * c.len();
    assert!(c.reserved() >= bytes as u64);
    assert!(c.empty() && c.reserved() == 0);
    assert_eq!((c.doublings(), c.len()), (0, 0));

    // Not past the quota.
    *cx.tx.engine().core().spill_quota_override.lock().unwrap() = Some(32 << 10);
    let mut c = ElementCache::default();
    for i in 0..100 * N {
        ask(&mut c, &mut cx, i * 7919 % 1009 * i % (6 * N));
    }
    assert!(
        c.reserved() <= 32 << 10 && c.len() as u64 > N,
        "{}",
        c.len()
    );
    TUNED.set(None);
}

/// rmp #682: large records that replace many small ones take the place of
/// their buffers too, so that the charge covers what the cache holds.
#[test]
fn the_buffers_of_a_cache_shrink_with_its_records() {
    let (_d, e) = db();
    *e.core().spill_quota_override.lock().unwrap() = Some(1 << 20);
    TUNED.set(Some((u32::MAX, 1 << 20)));
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut st = state(None);
    let mut cx = Cx {
        tx: &mut tx,
        st: &mut st,
    };
    let slot = std::mem::size_of::<((bool, u64), u64)>() + 1;
    let kept = std::mem::size_of::<Kept>();
    let mut c = ElementCache::default();
    let large = |id: u64| {
        let mut v = Vec::new();
        let text = Value::String("x".repeat(3900).into());
        crate::types::record::encode(&[], &[(7, text), (8, Value::Int(id as i64))], &mut v)
            .unwrap();
        ElementRecord::Node(crate::storage::graph::NodeBytes::new(v).unwrap())
    };
    let mut most = 0;
    for id in 0..6000 {
        let rec = if id < 5000 {
            small(id as i64)
        } else {
            large(id)
        };
        c.insert(&mut cx, true, id, rec, NO_LABEL).unwrap();
        most = most.max(c.len());
        let buffers = c.kept.capacity() * kept + c.map.capacity() * 8 / 7 * slot;
        assert!(
            c.len() < 8 || buffers <= ElementCache::ENTRY_BYTES * c.len(),
            "{id}: {buffers} bytes for {} records",
            c.len()
        );
        assert!(c.get(true, id, NO_LABEL).is_some());
    }
    assert!(most > 3000 && c.len() < 300, "{most}, then {}", c.len());
    TUNED.set(None);
}

/// rmp #680: a label is counted for the records read to test it alone, and one
/// whose number the cache does not keep for none.
#[test]
fn a_record_keeps_the_label_it_was_read_for() {
    let (_d, e) = db();
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut st = state(None);
    let mut cx = Cx {
        tx: &mut tx,
        st: &mut st,
    };
    let mut c = ElementCache::default();
    let labels = [
        3,
        u64::from(u32::MAX) - 1,
        u64::from(u32::MAX),
        1 << 32 | 3,
        NO_LABEL,
    ];
    for (id, label) in (0..).zip(labels) {
        c.insert(&mut cx, true, id, small(1), label).unwrap();
    }
    let of = |c: &ElementCache| c.kept.iter().map(Kept::label).collect::<Vec<_>>();
    assert_eq!(of(&c), [3, labels[1], NO_LABEL, NO_LABEL, NO_LABEL]);
    // Asked for its label again, then for something else.
    assert!(c.get(true, 0, 3).is_some());
    assert_eq!(of(&c)[0], 3);
    assert!(c.get(true, 0, NO_LABEL).is_some());
    assert_eq!(of(&c)[0], NO_LABEL);
}

/// rmp #682: in a cache that grew, a record that served tests of one label
/// alone pays for a label set when as many records entered after it as the
/// cache held at first, once, and not only when it leaves.
#[test]
fn a_record_pays_for_a_label_set_as_early_as_without_growth() {
    const N: u64 = 64;
    let (_d, e) = db();
    *e.core().spill_quota_override.lock().unwrap() = Some(8 << 20);
    TUNED.set(Some((u32::MAX, N as usize)));
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut st = state(None);
    let mut cx = Cx {
        tx: &mut tx,
        st: &mut st,
    };
    let mut c = ElementCache::default();
    // Each node in a block of its own, whose counter takes 120 bytes.
    let add = |c: &mut ElementCache, cx: &mut Cx<'_>, n: u64| {
        c.insert(cx, true, n * BLOCK, small(1), 3).unwrap();
        cx.st.label_sets.held().1 / 120
    };
    for n in 0..N {
        assert_eq!(add(&mut c, &mut cx, n), 0);
    }
    let few = N / ElementCache::GROWS as u64;
    for n in N / 2 - few..N / 2 {
        assert!(c.get(true, n * BLOCK, NO_LABEL).is_some());
    }
    for n in 1..=N / 2 {
        // Those asked for something else never pay.
        assert_eq!(add(&mut c, &mut cx, N - 1 + n), n.min(N / 2 - few));
        assert_eq!((c.doublings(), c.len() as u64), (1, N + n));
        let labels: Vec<u64> = c.kept.iter().map(Kept::label).collect();
        let paid = n as usize;
        assert!(labels[..paid].iter().all(|l| *l == NO_LABEL), "{n}");
        assert_eq!(labels[N as usize / 2..], vec![3; N as usize / 2 + paid]);
        if n < N / 2 - few {
            assert_eq!(labels[paid], 3, "{n}");
        }
    }
    TUNED.set(None);
}

lpg_test! {
    /// rmp #682: a statement returns the same rows without a cache, with one
    /// of few records that grows, with one of many, and with little memory.
    fn a_cache_that_grows_changes_no_row(ctx) {
        let mut rng = ctx.stream("cache");
        let mut grew = 0;
        for cap in [64 << 20, 2 << 20] {
            let (_d, e) = db_with_cap(cap);
            chains(&e, 60);
            rows(&e, "MATCH (s:S), (m:M) WHERE MOD(s.a, 9) = MOD(m.x, 4) INSERT (s)-[:R {k: s.a}]->(m)");
            rows(&e, "MATCH (s:S), (m:M) WHERE MOD(s.a, 7) = m.x INSERT (m)~[:U {k: s.c}]~(s)");
            let texts = [
                "MATCH (s:S)-[r:R]->(m:M) RETURN s.a AS a, s.b AS b, r.k AS k, m.y AS y",
                "MATCH (s:S)-[r:R]->(m:M)-[u:U]-(o) RETURN s.a AS a, m.y AS y, u.k AS k, o.b AS b",
                "MATCH (s:S)-[:R]->(m:M)<-[:R]-(o:S) WHERE o.c <= s.c RETURN s.b AS b, o.b AS o, m.x AS x",
                "MATCH (s:S)-[:R]->(m) RETURN m.y AS y, m IS LABELED X AS l, COUNT(s.b) AS n GROUP BY y, l",
                "MATCH (s:S)-[r]-(m) RETURN r.k AS k, r.w AS w, m IS LABELED X AS l, m.y AS y, m.b AS b",
                "MATCH (s:S)-[:R]->(m:M) WHERE EXISTS { (m)-[:U]-(o) WHERE o.c <= s.c } RETURN s.a AS a, m.x AS x",
                "MATCH (s:S)-[r:R]->(m:M) RETURN s.b AS b, r.k AS k, m.y AS y ORDER BY y, b, k",
            ];
            for text in texts {
                let go = |records: usize, quota: Option<u64>| {
                    *e.core().spill_quota_override.lock().unwrap() = quota;
                    TUNED.set(Some((u32::MAX, records)));
                    let mut tx = e.begin(Isolation::Snapshot).unwrap();
                    let mut c = run(text, &mut tx, &session(), &Params::new()).unwrap();
                    let r = collect(&mut c, &mut tx).unwrap_or_else(|e| panic!("{text}: {e}"));
                    TUNED.set(None);
                    *e.core().spill_quota_override.lock().unwrap() = None;
                    let mut r: Vec<String> = r.iter().map(|row| format!("{row:?}")).collect();
                    r.sort();
                    (r, c.st.elements.as_ref().unwrap().doublings())
                };
                let (want, none) = go(ElementCache::SIZE, Some(0));
                assert!(want.len() > 20 && none == 0, "{text}: {} rows", want.len());
                for _ in 0..6 {
                    let records = *[2, 3, 8, 20, ElementCache::SIZE].choose(&mut rng).unwrap();
                    let quota = *[None, None, Some(rng.random_range(0..60_000))].choose(&mut rng).unwrap();
                    let (got, n) = go(records, quota);
                    assert!(got == want, "{text}: {records} records, quota {quota:?}");
                    grew += n;
                }
            }
        }
        assert!(grew > 40, "the limit doubled {grew} times");
    }
}
