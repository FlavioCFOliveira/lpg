//! The mock storage wrappers of the test framework (TS-30 Test framework,
//! Storage stack; rmp #101).
//!
//! Each wrapper takes any [`Storage`] and passes every call through,
//! adding one behaviour, as Lucene's `mockfile` file systems do over the
//! JDK's (Lucene @ `3d903e3`, Apache-2.0,
//! `lucene/test-framework/src/java/org/apache/lucene/tests/mockfile/`):
//!
//! - [`AssertingStorage`] checks the contracts documented on [`Storage`]
//!   and [`crate::storage::StorageFile`].
//! - [`ExtrasStorage`] adds files the crate never creates (`ExtrasFS`).
//! - [`HandleTrackingStorage`] records each open handle with the backtrace
//!   of its creation and refuses more than a limit (`LeakFS`,
//!   `HandleLimitFS`).
//! - [`VerboseStorage`] logs every call (`VerboseFS`).
//!
//! A framework stack is [`stack`]: [`crate::storage::fault::FaultStorage`]
//! on top (sprint 9 DECISION 130), then the wrappers in the order of
//! [`Wrapper::ALL`], then [`VerboseStorage`] when `LPG_TEST_VERBOSE=1`,
//! then the base. Lucene builds its stack in the same order, `VerboseFS`
//! closest to the real file system and `ExtrasFS` outermost
//! (`util/TemporaryFilesSupplier.java:136-191`); `AssertingStorage` sits
//! above `ExtrasStorage`, so the directory `ExtrasStorage` creates is not
//! taken for a call of the crate.

use std::sync::Arc;

use crate::storage::Storage;

mod asserting;
mod extras;
mod handles;
mod verbose;

pub(crate) use asserting::{AssertingStorage, Violations};
pub(crate) use extras::{EXTRA_BYTES, EXTRA_DIR, EXTRA_FILE, ExtrasStorage};
pub(crate) use handles::{HANDLE_LIMIT, HandleTrackingStorage, Handles};
pub(crate) use verbose::VerboseStorage;

/// A wrapper that [`super::env::RandomEnv`] adds usually and leaves out
/// rarely. [`VerboseStorage`] is not one: `LPG_TEST_VERBOSE` decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Wrapper {
    /// [`AssertingStorage`].
    Asserting,
    /// [`ExtrasStorage`].
    Extras,
    /// [`HandleTrackingStorage`].
    HandleTracking,
}

impl Wrapper {
    /// Every wrapper, in stack order, top first.
    pub(crate) const ALL: [Wrapper; 3] =
        [Wrapper::Asserting, Wrapper::Extras, Wrapper::HandleTracking];

    /// Its type name, as `NOTE: env` prints it.
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Wrapper::Asserting => "AssertingStorage",
            Wrapper::Extras => "ExtrasStorage",
            Wrapper::HandleTracking => "HandleTrackingStorage",
        }
    }

    /// The wrapper named `name`.
    #[must_use]
    pub(crate) fn from_name(name: &str) -> Option<Wrapper> {
        Wrapper::ALL.into_iter().find(|w| w.name() == name)
    }
}

/// The wrappers `wrappers` (a subset of [`Wrapper::ALL`]) and, with
/// `verbose`, [`VerboseStorage`] over `base`, top first in the order of
/// the module documentation. `violations` and `handles` collect the
/// findings of [`AssertingStorage`] and [`HandleTrackingStorage`] for the
/// end-of-test checks.
#[must_use]
pub(crate) fn stack(
    base: Box<dyn Storage>,
    wrappers: &[Wrapper],
    verbose: bool,
    violations: &Arc<Violations>,
    handles: &Arc<Handles>,
) -> Box<dyn Storage> {
    let mut s = base;
    if verbose {
        s = Box::new(VerboseStorage::new(s));
    }
    for w in Wrapper::ALL.into_iter().rev() {
        if !wrappers.contains(&w) {
            continue;
        }
        s = match w {
            Wrapper::HandleTracking => Box::new(HandleTrackingStorage::new(s, handles.clone())),
            Wrapper::Extras => Box::new(ExtrasStorage::new(s)),
            Wrapper::Asserting => Box::new(AssertingStorage::new(s, violations.clone())),
        };
    }
    s
}

#[cfg(test)]
mod tests;
