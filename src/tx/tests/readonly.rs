//! Read sets of transactions that can never write (FR-TX-010, rmp #243):
//! the reads they do not record and the writes a transaction without a
//! read set refuses.

use super::*;
use crate::storage::error::Error;

/// The key of member `i` of group `g`: the group is the 2-byte prefix.
fn key(g: u16, i: u16) -> Vec<u8> {
    [g.to_be_bytes(), i.to_be_bytes()].concat()
}

/// FR-TX-010, rmp #243: a serializable transaction whose read set is
/// skipped records none of its reads (point and range), commits
/// although a later commit changed what it read, and read only its
/// snapshot. Every write after the skip fails and aborts it, so no
/// validated commit can lack its read set.
#[test]
fn a_skipped_read_set_records_nothing_and_refuses_writes() {
    let (_d, e) = db();
    let t = tree(&e);
    commit_puts(&e, t, &[(&key(1, 0), b"1"), (&key(2, 0), b"1")]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    assert!(tx.skip_read_set());
    assert_eq!(tx.get(t, &key(1, 0)).unwrap(), Some(b"1".to_vec()));
    assert_eq!(all(&mut tx, t).len(), 2);
    assert!(tx.reads.all_intervals().is_empty());
    commit_puts(&e, t, &[(&key(1, 0), b"2"), (&key(1, 1), b"2")]);
    assert_eq!(tx.get(t, &key(1, 0)).unwrap(), Some(b"1".to_vec()));
    assert_eq!(tx.commit().unwrap(), None);

    type Write = fn(&mut Transaction, Tree) -> crate::storage::error::Result<()>;
    let writes: [Write; 4] = [
        |tx, t| tx.put(t, &key(5, 0), b"x"),
        |tx, t| tx.delete(t, &key(2, 0)).map(drop),
        |tx, t| tx.drop_tree(t),
        |tx, _| {
            tx.create_tree(crate::storage::btree::Keys::default())
                .map(drop)
        },
    ];
    for w in writes {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        assert!(tx.skip_read_set());
        let err = w(&mut tx, t).unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)), "{err:?}");
        assert!(matches!(tx.get(t, &key(2, 0)), Err(Error::Aborted)));
    }
    assert_eq!(read(&e, t, &key(2, 0)), Some(b"1".to_vec()));
}

/// rmp #243: the read set is kept by a transaction that has written, and
/// under snapshot isolation there is none to skip.
#[test]
fn a_read_set_is_not_skipped_after_a_write_or_under_snapshot_isolation() {
    let (_d, e) = db();
    let t = tree(&e);
    commit_puts(&e, t, &[(&key(1, 0), b"1")]);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.put(t, &key(2, 0), b"2").unwrap();
    assert!(!tx.skip_read_set());
    tx.get(t, &key(1, 0)).unwrap();
    assert!(!tx.reads.all_intervals().is_empty());
    commit_puts(&e, t, &[(&key(1, 0), b"3")]);
    assert!(matches!(tx.commit(), Err(Error::Serialization)));
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    assert!(!tx.skip_read_set());
    tx.abort();
}
