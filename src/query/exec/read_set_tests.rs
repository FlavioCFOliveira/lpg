//! A statement that writes and whose read set fills the memory cap (rmp
//! #636; TS-15 Merging).

use std::sync::atomic::Ordering;

use super::Params;
use super::write_limit_tests::{count, exec, reopened};
use crate::tx::tests::db_with_cap;
use crate::tx::{Isolation, MERGES};
use crate::types::Value;

/// The statement of rmp #636, each awardee of a contract joined with each
/// other one: it reads every contract by its key and writes few edges. Before
/// the correction it was refused with some amounts of memory held elsewhere
/// and completed with larger ones.
#[test]
fn a_self_join_write_merges_its_reads_when_the_memory_ends() {
    const N: i64 = 8_000;
    let (d, e) = db_with_cap(2 << 20);
    // The test's wrapper encodes every row it checks.
    e.core().asserting_ops.store(false, Ordering::Relaxed);
    for from in (0..N).step_by(2_000) {
        let ids = (from..from + 2_000).map(Value::Int).collect();
        let p = Params::from([("ids".to_string(), Value::List(ids))]);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        // One contract in twenty has a second awardee.
        for text in [
            "FOR i IN $ids FILTER MOD(i, 20) > 0 INSERT (:C)-[:R]->(:E {k: 0})",
            "FOR i IN $ids FILTER MOD(i, 20) = 0 INSERT (:E {k: 0})<-[:R]-(:C)-[:R]->(:E {k: 1})",
        ] {
            exec(&mut tx, text, &p, u64::MAX).unwrap_or_else(|e| panic!("{from}: {e}"));
        }
        tx.commit().unwrap();
    }
    let join = "MATCH (c:C)-[:R]->(a:E), (c)-[:R]->(b:E) WHERE a.k < b.k INSERT (a)-[:T]->(b)";
    let merges = MERGES.get();
    for held in (0..=16).map(|k| k * (64 << 10)) {
        // Taken by another user of the memory, so that the last byte goes to
        // another reservation of the statement in each round.
        let other = e.pool().reserve(held).unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        exec(&mut tx, join, &Params::new(), u64::MAX)
            .unwrap_or_else(|e| panic!("{held} bytes held elsewhere: {e}"));
        drop(other);
        if held < 1 << 20 {
            tx.abort();
        } else {
            tx.commit().unwrap();
        }
    }
    assert!(MERGES.get() > merges, "no reservation merged the reads");
    let e = reopened(e, d.path());
    assert_eq!(count(&e, "(:E {k: 0})-[:T]->(:E {k: 1})"), N / 20);
    assert_eq!(count(&e, "(:E)-[:T]->(:E)"), N / 20);
}
