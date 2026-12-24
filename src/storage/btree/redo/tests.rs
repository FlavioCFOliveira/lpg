//! TS-30 Redo determinism: `redo(before, record) == after`, byte for byte,
//! for every page record kind on random pages, frozen-stamp rewrites
//! included. The end-to-end check over real batches is in
//! `storage::recovery::tests` (`redo_rebuilds_every_page_a_workload_changed`).

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::{Scratch, redo};
use crate::storage::btree::node::{self, Applied, Change, Encoder, Entries, Keys, Stamps, Value};
use crate::storage::datafile::Header;
use crate::storage::page::{self, PAGE_SIZE};
use crate::storage::wal::record::{self, Encoded, HDR_COUNT, decode};
use crate::test_support::lpg_test;

fn key(rng: &mut ChaCha8Rng) -> Vec<u8> {
    // A small key space, so that changes often meet existing keys.
    format!("key-{:03}", rng.random_range(0..400u32)).into_bytes()
}

fn stamps(rng: &mut ChaCha8Rng) -> Stamps {
    let created = if rng.random_bool(0.3) {
        0
    } else {
        rng.random_range(1..60)
    };
    let deleted = if rng.random_bool(0.7) {
        0
    } else {
        rng.random_range(created.max(1)..80)
    };
    Stamps {
        created,
        deleted,
        version: rng.random_bool(0.1),
    }
}

/// A leaf of tree 9 with up to 150 random entries, as a batch leaves one.
fn random_leaf(rng: &mut ChaCha8Rng, values: &[u8]) -> Vec<u8> {
    let mut p = vec![0u8; PAGE_SIZE];
    node::init_empty_leaf(&mut p, 9, Keys::Prefix);
    let mut enc = Encoder::default();
    for _ in 0..rng.random_range(0..150) {
        let k = key(rng);
        let v = if rng.random_bool(0.05) {
            Value::Overflow {
                len: rng.random_range(2049..20_000),
                first: rng.random_range(2..1000),
            }
        } else {
            Value::Inline(&values[..rng.random_range(0..40)])
        };
        let st = stamps(rng);
        if node::leaf_apply(&mut p, &k, Change::Put(v, st), &mut enc) == Some(Applied::Full) {
            break;
        }
    }
    page::set_lsn(&mut p, rng.random_range(1..1 << 30));
    p
}

lpg_test! {
    /// Every leaf record kind on random leaves: the leaf routine of the batch,
    /// logged and decoded, then redone on the page before it, gives the page
    /// after it, page LSN included. Rewrites that drop frozen stamps occur for
    /// every kind.
    fn redo_of_each_leaf_record_equals_the_change_on_random_leaves(ctx) {
        let mut rng = ctx.stream("pages");
        let values: Vec<u8> = (0..255u8).collect();
        let (mut es, mut enc) = (Entries::default(), Encoder::default());
        let mut s = Scratch::default();
        // Changes applied and frozen-stamp rewrites, per kind.
        let mut done = [0u32; 3];
        let mut rewrites = [0u32; 3];
        for i in 0..4_000u64 {
            let before = random_leaf(&mut rng, &values);
            let k = key(&mut rng);
            let (kind, change) = match rng.random_range(0..3) {
                0 => {
                    let v = if rng.random_bool(0.1) {
                        Value::Overflow {
                            len: 5000,
                            first: 77,
                        }
                    } else {
                        Value::Inline(&values[..rng.random_range(0..120)])
                    };
                    (0, Change::Put(v, stamps(&mut rng)))
                }
                1 => (1, Change::Delete),
                _ => (2, Change::Restamp(rng.random_range(1..90))),
            };
            let freeze = if rng.random_bool(0.5) {
                0
            } else {
                rng.random_range(1..60)
            };
            let mut after = before.clone();
            let applied = node::leaf_change(&mut after, &k, change, &mut es, &mut enc, freeze)
                .expect("a well-formed leaf");
            if !matches!(applied, Applied::Done(_)) {
                // Full or absent: the batch splits or logs nothing.
                assert_eq!(
                    after, before,
                    "a change that does not apply leaves the leaf"
                );
                continue;
            }
            let end = (1 << 31) + i;
            page::set_lsn(&mut after, end);
            let bytes = Encoded::leaf(5, freeze, &k, change).to_vec();
            let rec = decode(&bytes).expect("a well-formed record");
            let mut redone = before.clone();
            redo(&mut redone, &rec, end, &mut s).expect("the record redoes");
            assert_eq!(
                redone,
                after,
                "kind {kind}, freeze {freeze}"
            );
            done[kind] += 1;
            if node::leaf_has_frozen(&before, freeze) == Some(true) {
                rewrites[kind] += 1;
            }
        }
        assert!(done.iter().all(|&n| n >= 100), "{done:?}");
        assert!(rewrites.iter().all(|&n| n >= 20), "{rewrites:?}");
    }
}

lpg_test! {
    /// `FPI` and `HDR_SET` on random pages: the image restored, or the field
    /// set, and the page LSN at the record's end.
    fn redo_of_full_images_and_header_fields_equals_the_change(ctx) {
        let mut rng = ctx.stream("pages");
        let mut s = Scratch::default();
        for i in 0..200u64 {
            let before: Vec<u8> = (0..PAGE_SIZE).map(|_| rng.random()).collect();
            let image: Vec<u8> = (0..PAGE_SIZE).map(|_| rng.random()).collect();
            let end = 1000 + i;
            let bytes = Encoded::fpi(3, &image).to_vec();
            let mut redone = before.clone();
            redo(&mut redone, &decode(&bytes).unwrap(), end, &mut s).unwrap();
            let mut want = image.clone();
            page::set_lsn(&mut want, end);
            assert_eq!(redone, want);

            let mut h = Header {
                format_version: 2,
                free_list_head: rng.random(),
                free_list_tail: rng.random(),
                free_pages: rng.random(),
                next_tree_id: rng.random(),
                page_count: rng.random_range(1..1 << 40),
                uuid: rng.random(),
            };
            let mut before = vec![0u8; PAGE_SIZE];
            h.encode(&mut before);
            let field = rng.random_range(0..HDR_COUNT);
            let value: u64 = rng.random();
            match field {
                0 => h.free_list_head = value,
                1 => h.next_tree_id = value,
                2 => h.page_count = value,
                3 => h.free_list_tail = value,
                _ => h.free_pages = value,
            }
            let mut want = before.clone();
            h.write_fields(&mut want);
            page::set_lsn(&mut want, end);
            let bytes = Encoded::hdr_set(field, value).to_vec();
            let mut redone = before.clone();
            redo(&mut redone, &decode(&bytes).unwrap(), end, &mut s).unwrap();
            assert_eq!(redone, want, "field {field}");
            assert_eq!(Header::decode(&redone).unwrap(), h);
        }
        // A leaf record that does not apply in place, and a record that names
        // no page, are refused rather than applied.
        let mut leaf = vec![0u8; PAGE_SIZE];
        node::init_empty_leaf(&mut leaf, 9, Keys::Prefix);
        let gone = Encoded::leaf(1, 0, b"absent", Change::Delete).to_vec();
        assert!(redo(&mut leaf, &decode(&gone).unwrap(), 5, &mut s).is_err());
        let c = Encoded::commit(1, &Default::default(), 0).to_vec();
        assert!(redo(&mut leaf, &decode(&c).unwrap(), 5, &mut s).is_err());
        assert_eq!(record::COMMIT, c[4]);
    }
}
