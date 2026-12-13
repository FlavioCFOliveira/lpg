//! Spilling structures (TS-08, TS-20; rmp #122): `RowSpool`, the
//! first-in first-out spool of encoded rows, and `SpillMap`, the ordered
//! map that freezes sorted runs to spill files, each under a byte budget
//! that decides when they spill. Their files go to a caller's directory.

use std::path::Path;
use std::sync::Arc;

use crate::error::Error;
use crate::obs::MetricsSink;
use crate::storage::Storage;
use crate::storage::error;
use crate::storage::spill::{Budget, RowSpool, SpillDir, SpillMap};

/// A byte budget: it grants what fits under `limit` and refuses the
/// rest, so that a structure spills; what a structure cannot work without
/// is granted past the limit, as a statement's quota does.
#[derive(Debug, Clone, Copy)]
pub struct Limit {
    limit: u64,
    used: u64,
    peak: u64,
    refusals: u64,
}

impl Limit {
    /// A budget of `limit` bytes.
    #[must_use]
    pub fn new(limit: u64) -> Limit {
        Limit {
            limit,
            used: 0,
            peak: 0,
            refusals: 0,
        }
    }

    /// Bytes granted, and the most granted at once.
    #[must_use]
    pub fn granted(&self) -> (u64, u64) {
        (self.used, self.peak)
    }

    /// Requests refused.
    #[must_use]
    pub fn refusals(&self) -> u64 {
        self.refusals
    }
}

impl Budget for Limit {
    type Error = error::Error;

    fn try_grow(&mut self, bytes: u64) -> error::Result<bool> {
        if self.used + bytes > self.limit {
            self.refusals += 1;
            return Ok(false);
        }
        self.used += bytes;
        self.peak = self.peak.max(self.used);
        Ok(true)
    }

    fn must_grow(&mut self, bytes: u64) -> error::Result<()> {
        self.used += bytes;
        self.peak = self.peak.max(self.used);
        Ok(())
    }
}

/// A `RowSpool` whose file, if it needs one, is `<prefix>-<n>` in a
/// directory.
pub struct Spool(RowSpool);

impl std::fmt::Debug for Spool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spool")
            .field("len", &self.0.len())
            .finish_non_exhaustive()
    }
}

impl Spool {
    /// An empty spool.
    #[must_use]
    pub fn new(
        storage: Arc<dyn Storage>,
        dir: &Path,
        prefix: &str,
        sink: Arc<dyn MetricsSink>,
    ) -> Spool {
        Spool(RowSpool::new(SpillDir::caller(storage, dir, prefix, sink)))
    }

    /// Appends one record.
    ///
    /// # Errors
    ///
    /// A record of 4 GiB or more; a push after reading began; I/O errors.
    pub fn push(&mut self, rec: &[u8], b: &mut Limit) -> Result<(), Error> {
        Ok(self.0.push(rec, b)?)
    }

    /// The next record in push order.
    ///
    /// # Errors
    ///
    /// I/O errors; a damaged spill file.
    pub fn next(&mut self, b: &mut Limit) -> Result<Option<&[u8]>, Error> {
        Ok(self.0.next(b)?)
    }

    /// Records pushed.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.0.len()
    }

    /// Whether no record was pushed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.len() == 0
    }

    /// Whether it wrote its records to a file.
    #[must_use]
    pub fn spilled(&self) -> bool {
        self.0.spilled()
    }
}

/// A `SpillMap` whose runs, if it needs them, are `<prefix>-<n>` in a
/// directory.
pub struct Map(SpillMap);

impl std::fmt::Debug for Map {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Map")
            .field("runs", &self.0.runs())
            .finish_non_exhaustive()
    }
}

impl Map {
    /// An empty map.
    #[must_use]
    pub fn new(
        storage: Arc<dyn Storage>,
        dir: &Path,
        prefix: &str,
        sink: Arc<dyn MetricsSink>,
    ) -> Map {
        Map(SpillMap::new(SpillDir::caller(storage, dir, prefix, sink)))
    }

    /// Sets `key` to `value`.
    ///
    /// # Errors
    ///
    /// A key or value too long; I/O errors of a run.
    pub fn insert(&mut self, key: &[u8], value: &[u8], b: &mut Limit) -> Result<(), Error> {
        Ok(self.0.insert(key, value, b)?)
    }

    /// Reads the value of `key` into `value`; whether the map holds it.
    ///
    /// # Errors
    ///
    /// I/O errors; a damaged run.
    pub fn get(&mut self, key: &[u8], value: &mut Vec<u8>) -> Result<bool, Error> {
        Ok(self.0.get(key, value)?)
    }

    /// Runs frozen to files.
    #[must_use]
    pub fn runs(&self) -> usize {
        self.0.runs()
    }
}
