//! Seeds (TS-30 Benchmark framework, Feeds, Seeds; rmp #114): one root seed,
//! `LPG_BENCH_SEED`, printed in hexadecimal; one `ChaCha8Rng` stream per
//! thread and per source, derived from the root by the label of the stream.
//!
//! `fmix64`, `murmur3` and the derivation `root ^ fmix64(murmur3(label))`
//! are copied from lpg's own test framework, `src/test_support/random.rs`
//! (`stream_seed`), so that a benchmark stream and a test stream are
//! derived the same way; that module is `cfg(test)` and cannot be shared
//! by path (rmp #118 DECISION). `ChaCha8Rng` is used because rand_core
//! treats a change of a seeded generator's output as "a value-breaking
//! change" (`rand_core-0.10.1/src/seedable_rng.rs:107-108`).

use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;

/// MurmurHash3's 64-bit finaliser.
#[must_use]
pub const fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^= k >> 33;
    k
}

/// The first 64-bit word of MurmurHash3 `x64_128` of `bytes` with seed 0,
/// as SMHasher's `MurmurHash3_x64_128` computes it on a little-endian
/// machine (blocks read as little-endian words).
#[must_use]
pub fn murmur3(bytes: &[u8]) -> u64 {
    const C1: u64 = 0x87c3_7b91_1142_53d5;
    const C2: u64 = 0x4cf5_ad43_2745_937f;
    let (mut h1, mut h2) = (0u64, 0u64);
    let (blocks, tail) = bytes.as_chunks::<16>();
    for block in blocks {
        let mut k1 = u64::from_le_bytes(block[..8].try_into().expect("8 bytes"));
        let mut k2 = u64::from_le_bytes(block[8..].try_into().expect("8 bytes"));
        k1 = k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        h1 ^= k1;
        h1 = h1
            .rotate_left(27)
            .wrapping_add(h2)
            .wrapping_mul(5)
            .wrapping_add(0x52dc_e729);
        k2 = k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        h2 ^= k2;
        h2 = h2
            .rotate_left(31)
            .wrapping_add(h1)
            .wrapping_mul(5)
            .wrapping_add(0x3849_5ab5);
    }
    let (mut k1, mut k2) = (0u64, 0u64);
    for (i, &b) in tail.iter().enumerate() {
        if i < 8 {
            k1 |= u64::from(b) << (8 * i);
        } else {
            k2 |= u64::from(b) << (8 * (i - 8));
        }
    }
    if tail.len() > 8 {
        h2 ^= k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
    }
    if !tail.is_empty() {
        h1 ^= k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
    }
    let len = bytes.len() as u64;
    h1 ^= len;
    h2 ^= len;
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    h1 = fmix64(h1);
    h2 = fmix64(h2);
    h1.wrapping_add(h2)
}

/// The seed of the stream `label` under the root seed `root`.
#[must_use]
pub fn stream_seed(root: u64, label: &str) -> u64 {
    root ^ fmix64(murmur3(label.as_bytes()))
}

/// The generator of the stream `label` under `root`.
#[must_use]
pub fn stream(root: u64, label: &str) -> ChaCha8Rng {
    ChaCha8Rng::seed_from_u64(stream_seed(root, label))
}

/// A seed in upper-case hexadecimal without leading zeros, as lpg's test
/// seeds are printed.
#[must_use]
pub fn format_seed(seed: u64) -> String {
    format!("{seed:X}")
}

/// Parses a seed of one to sixteen hexadecimal digits, with or without
/// `0x`.
///
/// # Errors
///
/// A message naming the text.
pub fn parse_seed(text: &str) -> Result<u64, String> {
    let t = text.trim();
    let h = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    if h.is_empty() || h.len() > 16 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "not a seed of 1 to 16 hexadecimal digits: {text:?}"
        ));
    }
    u64::from_str_radix(h, 16).map_err(|e| format!("seed {text:?}: {e}"))
}

/// The root seed: `LPG_BENCH_SEED`, else one drawn from the operating
/// system.
///
/// # Errors
///
/// An invalid `LPG_BENCH_SEED`.
pub fn root_seed() -> Result<u64, String> {
    match std::env::var("LPG_BENCH_SEED") {
        Ok(v) if !v.trim().is_empty() => parse_seed(&v),
        _ => {
            use rand::Rng as _;
            Ok(rand::make_rng::<ChaCha8Rng>().next_u64())
        }
    }
}
