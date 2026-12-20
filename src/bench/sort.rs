//! The external merge sort (TS-08, TS-26; rmp #122): runs written to
//! spill files when the budget is full, then merged.

use crate::error::Error;
use crate::storage::sort;

/// A sort in progress ([`super::engine::Engine::sorter`]).
pub struct Sorter(pub(crate) sort::Sorter);

impl std::fmt::Debug for Sorter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sorter")
            .field("runs", &self.0.runs())
            .finish_non_exhaustive()
    }
}

impl Sorter {
    /// Adds one record.
    ///
    /// # Errors
    ///
    /// A key over 1 024 bytes; I/O errors of a run.
    pub fn push(&mut self, key: &[u8], value: &[u8]) -> Result<(), Error> {
        Ok(self.0.push(key, value)?)
    }

    /// Runs written so far.
    #[must_use]
    pub fn runs(&self) -> usize {
        self.0.runs()
    }

    /// Ends the input: the sorted records.
    ///
    /// # Errors
    ///
    /// I/O errors of the merge.
    pub fn finish(self) -> Result<Sorted, Error> {
        Ok(Sorted(self.0.finish()?))
    }
}

/// A record: its key and its value.
pub type Record<'a> = (&'a [u8], &'a [u8]);

/// The sorted records of a [`Sorter`].
pub struct Sorted(pub(crate) sort::Sorted);

impl std::fmt::Debug for Sorted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sorted")
            .field("len", &self.0.len())
            .finish_non_exhaustive()
    }
}

impl Sorted {
    /// Records in all.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.len() == 0
    }

    /// The next record in key order.
    ///
    /// # Errors
    ///
    /// I/O errors of the merge.
    pub fn next_record(&mut self) -> Result<Option<Record<'_>>, Error> {
        Ok(self.0.next_record()?)
    }
}
