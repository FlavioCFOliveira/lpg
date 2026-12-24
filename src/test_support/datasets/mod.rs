//! The dataset harness (TS-30 Test framework, Datasets; rmp #108): lpg
//! exercised on public datasets, ingested as production loads data, in
//! bulk and in parallel, with no dataset content in the repository (sprint
//! 9 DECISION 99).
//!
//! - [`catalogue`]: `tests/datasets/catalogue.json` (metadata only) and
//!   the cache `LPG_DATASETS_DIR`, filled by `.config/datasets.sh fetch`.
//! - [`prepare`]: decompression and conversion to lpg's CSV import format
//!   on a thread pool, one job per source file, cached by checksum, with a
//!   deterministic merge; the node partitions of the parallel path.
//! - [`ingest`]: the bulk path (`ImportMode::FastLoad`), the parallel path
//!   (*K* sessions: node parts by `ImportMode::Transactional` imports,
//!   then edges by GQL batches) and the equivalence oracle
//!   ([`ingest::GraphDigest`]).
//!
//! A dataset test is an `lpg_test!` of group `Datasets`: without
//! `LPG_TEST_DATASETS` it prints `SKIPPED datasets`; with it but without
//! its files it fails and prints the fetch command
//! ([`super::TestContext::dataset_files`]). The converters of the three
//! datasets come with rmp #109 (Portal BASE: [`portal_base`], its
//! independent oracle [`portal_base_oracle`] and the suite), #110 (LDBC
//! SNB: [`ldbc_snb`], its GQL in `src/suites/ldbc_snb/`, and the suite) and
//! #111 (LDBC Graphalytics: [`graphalytics`] and the suite).

pub(crate) mod catalogue;
pub(crate) mod graphalytics;
pub(crate) mod ingest;
pub(crate) mod ldbc_snb;
pub(crate) mod portal_base;
pub(crate) mod portal_base_oracle;
pub(crate) mod prepare;

#[cfg(test)]
mod graphalytics_tests;
#[cfg(test)]
mod ldbc_snb_tests;
#[cfg(test)]
mod portal_base_tests;
#[cfg(test)]
mod tests;

pub(crate) use ingest::check_equivalence;
pub(crate) use prepare::{Converter, prepare};
