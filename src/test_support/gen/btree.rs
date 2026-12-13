//! Seeded B+tree keys and values (TS-30 Generators; rmp #103).
//!
//! Keys come in runs that share a prefix, as the keys of one node, label
//! or index value share theirs (TS-06), so that prefix compression and
//! separator choice see long common prefixes; their lengths reach the
//! key limit of the tree they are for, [`crate::storage::btree::node::MAX_KEY`]
//! or [`crate::storage::btree::MAX_STAMPED_KEY`], and they hold the bytes
//! `0x00` and `0xFF` that the order-preserving encodings use. Values are
//! empty, small, at the inline limit
//! ([`crate::storage::btree::node::MAX_INLINE`]), one byte over it, or
//! several pages long, so that overflow chains are exercised. Lucene's
//! `TestUtil.randomBinaryTerm` and the shared-prefix terms of its
//! postings tests play the same role (Lucene @ `3d903e3`, Apache-2.0,
//! `lucene/test-framework/src/java/org/apache/lucene/tests/util/TestUtil.java`).

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use crate::storage::btree::node::MAX_INLINE;
use crate::storage::page::PAGE_SIZE;

/// `n` distinct keys of at most `max_key` bytes, sorted: runs of one to
/// eight keys share a prefix of one to `max_key / 2` bytes.
///
/// # Panics
///
/// If `max_key` is below 8.
pub(crate) fn keys(rng: &mut ChaCha8Rng, n: usize, max_key: usize) -> Vec<Vec<u8>> {
    assert!(max_key >= 8, "a key limit of at least 8 bytes");
    let mut out = std::collections::BTreeSet::new();
    let mut attempts = 0;
    while out.len() < n {
        attempts += 1;
        assert!(attempts < n * 64 + 64, "cannot draw {n} distinct keys");
        let len = rng.random_range(1..=max_key / 2);
        let prefix = key(rng, len);
        for _ in 0..rng.random_range(1..=8) {
            let len = match rng.random_range(0..8) {
                0 => max_key,
                1 => prefix.len(),
                _ => rng.random_range(prefix.len()..=max_key),
            };
            let mut k = prefix.clone();
            k.extend(key(rng, len - prefix.len()));
            out.insert(k);
            if out.len() == n {
                break;
            }
        }
    }
    out.into_iter().collect()
}

/// `len` key bytes: mostly ASCII letters, with `0x00`, `0x01`, `0xFE` and
/// `0xFF` one byte in eight.
fn key(rng: &mut ChaCha8Rng, len: usize) -> Vec<u8> {
    (0..len)
        .map(|_| match rng.random_range(0..32) {
            0 => 0x00,
            1 => 0x01,
            2 => 0xFE,
            3 => 0xFF,
            _ => rng.random_range(b'a'..=b'z'),
        })
        .collect()
}

/// A value: empty, up to 64 bytes, exactly [`MAX_INLINE`] bytes, one byte
/// more, or one to three pages long.
pub(crate) fn value(rng: &mut ChaCha8Rng) -> Vec<u8> {
    let len = match rng.random_range(0..8) {
        0 => 0,
        1 => MAX_INLINE,
        2 => MAX_INLINE + 1,
        3 => rng.random_range(PAGE_SIZE..=3 * PAGE_SIZE),
        _ => rng.random_range(1..=64),
    };
    (0..len).map(|_| rng.random::<u8>()).collect()
}

/// The variants of a key set and its values, as the coverage tests count
/// them.
#[must_use]
pub(crate) fn variants(keys: &[Vec<u8>], values: &[Vec<u8>], max_key: usize) -> Vec<&'static str> {
    let mut out = Vec::new();
    if keys.iter().any(|k| k.len() == max_key) {
        out.push("key at the limit");
    }
    if keys.iter().any(|k| k.len() <= 4) {
        out.push("short key");
    }
    if keys
        .windows(2)
        .any(|w| w[0].iter().zip(&w[1]).take_while(|(a, b)| a == b).count() >= 16)
    {
        out.push("shared prefix of 16 bytes or more");
    }
    if keys.windows(2).any(|w| w[1].starts_with(&w[0])) {
        out.push("key prefix of the next key");
    }
    if keys.iter().any(|k| k.contains(&0x00)) {
        out.push("0x00 byte");
    }
    if keys.iter().any(|k| k.contains(&0xFF)) {
        out.push("0xFF byte");
    }
    for v in values {
        out.push(match v.len() {
            0 => "empty value",
            n if n == MAX_INLINE => "value at the inline limit",
            n if n == MAX_INLINE + 1 => "value one byte over the inline limit",
            n if n >= PAGE_SIZE => "overflow value of a page or more",
            _ => "small value",
        });
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Every variant [`variants`] reports.
pub(crate) const VARIANTS: [&str; 11] = [
    "key at the limit",
    "short key",
    "shared prefix of 16 bytes or more",
    "key prefix of the next key",
    "0x00 byte",
    "0xFF byte",
    "empty value",
    "value at the inline limit",
    "value one byte over the inline limit",
    "overflow value of a page or more",
    "small value",
];
