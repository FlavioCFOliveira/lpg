//! Summaries of committed write-key sets (TS-15 Summaries, design D3, rmp
//! #76) on the real engine: with Qw forced tiny, the serializable
//! scenarios still fail (no false negative); a long serializable reader
//! keeps the state bounded; summaries go once the horizon passes them.

use super::*;
use crate::storage::btree::MAX_KEY;
use crate::storage::error::Error;
use crate::test_support::history::elle;
use crate::test_support::lpg_test;
use crate::tx::conflict::{FORCED_QW, SUMMARIES_PER_TREE};

/// Forces Qw to its value for every database created on this thread while
/// it lives (`FORCED_QW`); restores the default when dropped, also on a
/// panic.
struct ForcedQw;

impl ForcedQw {
    fn new(qw: u64) -> ForcedQw {
        FORCED_QW.with(|f| f.set(Some(qw)));
        ForcedQw
    }
}

impl Drop for ForcedQw {
    fn drop(&mut self) {
        FORCED_QW.with(|f| f.set(None));
    }
}

/// The tiny quotas: 0 folds every set at once; 100 bytes keeps about one
/// small set exact and folds the older ones.
const TINY: [u64; 2] = [0, 100];

/// Every write-skew and read-write conflict scenario of the serializable
/// suite (`isolation`, `hermitage`) fails as it does with exact sets.
#[test]
fn with_qw_forced_tiny_every_serializable_conflict_scenario_still_fails() {
    for qw in TINY {
        let _qw = ForcedQw::new(qw);
        super::isolation::write_skew_fails_one_transaction_under_serializable_and_none_under_snapshot();
        super::isolation::a_commit_whose_read_was_overwritten_fails_validation();
        super::isolation::a_failed_transaction_ran_its_operations_once();
        super::isolation::a_drop_committed_after_a_read_of_the_tree_fails_the_readers_commit();
        super::isolation::deleting_an_absent_key_conflicts_with_its_concurrent_insert();
        super::hermitage::g2_item_write_skew_fails_only_under_serializable();
        super::hermitage::g2_anti_dependency_cycles_fail_only_under_serializable();
    }
}

/// The forced quota reaches the engine: a commit there is summarised.
#[test]
fn a_forced_quota_reaches_the_engine() {
    let _qw = ForcedQw::new(0);
    let (_d, e) = db();
    // The collector would free the summary at once: no snapshot needs it.
    pause_gc(&e);
    let committed = &e.core().mvcc.committed;
    assert_eq!(committed.qw_for(CAP), 0);
    let t = tree(&e);
    commit_puts(&e, t, &[(b"k", b"v")]);
    assert_eq!(committed.len(), 0);
    assert!(!committed.usage().2.is_empty());
}

lpg_test! {
    /// Elle finds no anomaly in eight-thread serializable histories, on tree
    /// entries and on graph operations, when every write-key set is folded
    /// at once (Qw = 0).
    fn with_qw_zero_elle_finds_no_anomaly_in_serializable_histories(ctx) {
        let _qw = ForcedQw::new(0);
        for (list, keys, name) in [(true, 6, "list-append"), (false, 4, "rw-register")] {
            let h = super::elle::workload(ctx, Isolation::Serializable, list, 8, 40, keys);
            let v = elle(&format!("qw0-{name}-8"), &h.to_edn(), name, "serializable");
            assert!(v.valid, "{name}: {}\n{}", v.path.display(), v.output);
        }
        let h = super::elle::graph_workload(ctx, Isolation::Serializable, true, 8, 40, 6);
        let v = elle(
            "qw0-graph-list-append-8",
            &h.to_edn(),
            "list-append",
            "serializable",
        );
        assert!(v.valid, "graph: {}\n{}", v.path.display(), v.output);
    }
}

/// Under a serializable reader that stays open across 5 000 commits, the
/// committed write-key state stays within Qw plus eight summaries of at
/// most 2 × `MAX_KEY` + 48 bytes per tree, and a commit long folded still
/// fails the reader. Once the reader ends, a pass frees every set and
/// summary, and their charge. With Qw = 4 KiB the exact sets fill and
/// every touched tree reaches eight summaries within the first few hundred
/// commits; the 10⁵-commit run is the unit test
/// `memory_stays_bounded_under_a_long_reader_for_a_hundred_thousand_commits`
/// on the same registration path (`crate::tx::conflict`).
#[test]
fn a_long_reader_keeps_the_state_bounded_and_the_horizon_frees_it() {
    let qw = 4 << 10;
    let _qw = ForcedQw::new(qw);
    let (_d, e) = db();
    pause_gc(&e);
    let committed = &e.core().mvcc.committed;
    let (t, u) = (tree(&e), tree(&e));
    commit_puts(&e, t, &[(b"x", b"0")]);
    // Frees what precedes the reader, so the state below is its own.
    crate::tx::gc::pass(e.core()).unwrap();
    let mut reader = e.begin(Isolation::Serializable).unwrap();
    assert_eq!(reader.get(t, b"x").unwrap(), Some(b"0".to_vec()));
    commit_puts(&e, t, &[(b"x", b"1")]);
    let mut peak = 0;
    for i in 0..5_000u32 {
        commit_puts(&e, u, &[(&i.to_be_bytes(), b"v")]);
        let (exact, summarised, per_tree) = committed.usage();
        assert!(exact <= qw);
        assert!(per_tree.iter().all(|&n| n <= SUMMARIES_PER_TREE));
        let bound =
            qw + per_tree.len() as u64 * SUMMARIES_PER_TREE as u64 * (2 * MAX_KEY as u64 + 48);
        assert!(
            exact + summarised <= bound,
            "{exact} + {summarised} > {bound}"
        );
        peak = peak.max(exact + summarised);
    }
    // Nothing above the reader's snapshot is freed while it runs.
    let before = committed.usage();
    let p = crate::tx::gc::pass(e.core()).unwrap();
    assert_eq!(p.write_keys, 0);
    assert_eq!(committed.usage(), before);
    assert!(before.1 > 0, "sets were folded");
    reader.put(u, b"w", b"1").unwrap();
    assert!(matches!(reader.commit(), Err(Error::Serialization)));
    // The reader has ended: the horizon passes every set and summary.
    let p = crate::tx::gc::pass(e.core()).unwrap();
    assert!(p.write_keys > 0);
    assert_eq!(committed.usage(), (0, 0, vec![]));
    assert!(peak > 0);
}
