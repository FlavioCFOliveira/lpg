//! Reusable conformance suites (TS-30 Conformance suites; rmp #104).
//!
//! Where several implementations share one contract, one suite tests them
//! all, so a new implementation or wrapper is covered by adding one line,
//! as Lucene's `BaseDirectoryTestCase` covers every `Directory` and its
//! `Base*FormatTestCase` classes cover every codec format (Lucene @
//! `3d903e3`, Apache-2.0, `lucene/test-framework/src/java/org/apache/lucene/tests/`):
//!
//! * [`storage::storage_conformance`]: the [`crate::storage::Storage`] and
//!   [`crate::storage::StorageFile`] contract;
//! * [`format::format_conformance`]: the round trip and invalid records of
//!   a bulk format;
//! * [`io_errors::random_io_errors`]: write workloads under seeded random
//!   I/O errors, then a crash, a reopen, the integrity check and the
//!   durability oracle.
//!
//! The instantiations are in `tests.rs`. `conditions.rs` holds the conditions of
//! ISO/IEC 39075, each with the statement that raises it (rmp #593).

#[cfg(test)]
mod conditions;
pub(crate) mod format;
pub(crate) mod io_errors;
pub(crate) mod storage;

#[cfg(test)]
mod tests;
