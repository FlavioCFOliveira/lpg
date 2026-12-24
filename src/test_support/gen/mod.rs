//! Seeded generators of every component input (TS-30 Generators; rmp
//! #103).
//!
//! Each generator takes `&mut ChaCha8Rng`, the test's generator
//! (`ctx.rng()`) or one of its streams (`ctx.stream(label)`), and is a
//! pure function of its state: no global state, no clock, and no output
//! order taken from `HashMap` iteration, so one seed gives the same bytes
//! on every run and build (TS-30 Generator). They play the role of
//! Lucene's `TestUtil` random strings, numbers and Unicode, `RandomPicks`
//! and `LineFileDocs` (Lucene @ `3d903e3`, Apache-2.0,
//! `lucene/test-framework/src/java/org/apache/lucene/tests/util/`), and of
//! Turso's `sql_generation` (Turso @ `1ce6968`, MIT) for statements:
//!
//! * [`values`]: runtime values and property values;
//! * [`names`]: labels, edge types and property keys;
//! * [`graph`]: property graphs, uniform and Zipf degrees;
//! * [`schema`]: indexes and constraints valid for a graph;
//! * [`gql`]: semantic GQL statements with their expected effect;
//! * [`import`]: import files in every format, with invalid records;
//! * [`btree`]: B+tree keys and values;
//! * `bolt` (feature `bolt`): PackStream values with their bytes, chunk
//!   divisions and malformed messages.
//!
//! Each generator module names the variants it produces (`VARIANTS`) and
//! a function that reports the variants of an output; the tests count
//! them over the fixed seeds 0 to 999 ([`COVERAGE_SEEDS`]).

#[cfg(feature = "bolt")]
pub(crate) mod bolt;
pub(crate) mod btree;
pub(crate) mod gql;
pub(crate) mod graph;
pub(crate) mod import;
pub(crate) mod names;
pub(crate) mod schema;
pub(crate) mod values;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

/// The seeds of the coverage tests: fixed, not drawn, so that a variant
/// of probability *p* is missed by chance with probability
/// (1 − *p*)^1000 on no run instead of on some runs (rmp #100 DECISION
/// 1051).
pub(crate) const COVERAGE_SEEDS: std::ops::Range<u64> = 0..1000;

/// Counts of the variants a generator produced.
#[derive(Debug, Default)]
pub(crate) struct Coverage(BTreeMap<String, u64>);

impl Coverage {
    /// Counts one occurrence of `variant`.
    pub(crate) fn add(&mut self, variant: impl Into<String>) {
        *self.0.entry(variant.into()).or_default() += 1;
    }

    /// Fails unless every variant of `declared` occurred, and no other.
    ///
    /// # Panics
    ///
    /// If one is missing or unknown, naming them and the counts.
    pub(crate) fn assert_covers(&self, what: &str, declared: &[&str]) {
        let missing: Vec<&&str> = declared
            .iter()
            .filter(|d| !self.0.contains_key(**d))
            .collect();
        let unknown: Vec<&String> = self
            .0
            .keys()
            .filter(|k| !declared.contains(&k.as_str()))
            .collect();
        assert!(
            missing.is_empty() && unknown.is_empty(),
            "{what}: missing variants {missing:?}, unknown variants {unknown:?}, counts {:?}",
            self.0
        );
    }
}
