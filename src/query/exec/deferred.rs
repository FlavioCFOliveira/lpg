//! The error of a row that waits behind the rows before it (rmp #523;
//! [TS-20] Errors of a row).
//!
//! Operators work a batch at a time, but a statement gives its rows as if
//! they were computed one at a time: the rows before a failing one are
//! returned, and a consumer that needs no more, such as `LIMIT`, never meets
//! the error. An operator that fails on a row while it holds good ones
//! returns those, and the error at its next call. PostgreSQL's executor,
//! which returns one row per call, has this behaviour by construction (R-PG @
//! `9d8a5ab` `src/backend/executor/nodeLimit.c` `ExecLimit`; studied, nothing
//! copied).
//!
//! Every operator that can hold rows when it, or its input, fails keeps one
//! [`Deferred`]. The error is never lost to a consumer that asks for the next
//! row: until a `reset`, the operator gives it, and a further call fails too.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

use super::Cx;
use crate::error::Error;
use crate::query::expr::internal;

/// Whether an operator has failed since its last `reset`, and the error it
/// has still to give (module documentation).
#[derive(Debug, Default)]
pub(super) enum Deferred {
    /// It has not failed.
    #[default]
    None,
    /// The error, due once the rows before it are returned.
    Due(Error),
    /// The error was given.
    Given,
}

impl Deferred {
    /// Whether the operator has failed: it reads no more input.
    pub(super) fn waits(&self) -> bool {
        !matches!(self, Deferred::None)
    }

    /// Takes the outcome `r` of a call that has made good rows, or none
    /// (`rows`). An error of a row waits behind them; the caller returns them.
    ///
    /// # Errors
    ///
    /// The error of `r`, if there is no row to return first or it stops the
    /// statement at once ([`Cx::is_of_row`]).
    pub(super) fn meet(
        &mut self,
        cx: &Cx<'_>,
        rows: bool,
        r: Result<(), Error>,
    ) -> Result<(), Error> {
        let Err(e) = r else { return Ok(()) };
        if rows && cx.is_of_row(&e) {
            *self = Deferred::Due(e);
            return Ok(());
        }
        *self = Deferred::Given;
        Err(e)
    }

    /// Gives the error that waits. An operator calls it before it works, or
    /// once it has returned the rows it held.
    ///
    /// # Errors
    ///
    /// The error; an internal one if it was given before, so that a consumer
    /// that went on after an error cannot take what follows for the result.
    pub(super) fn due(&mut self) -> Result<(), Error> {
        if !self.waits() {
            return Ok(());
        }
        match std::mem::replace(self, Deferred::Given) {
            Deferred::Due(e) => Err(e),
            _ => Err(internal("an operator called again after its error")),
        }
    }
}

/// Whether `e` can be the error of one row. Any other stops the statement at
/// once: a failure of the storage (08) or of the transaction (25, 40), which
/// cancellation and the time limit are, an internal or I/O error (50), and
/// exhausted resources (51).
pub(crate) fn is_row_error(e: &Error) -> bool {
    !matches!(&e.code()[..2], "08" | "25" | "40" | "50" | "51")
}

impl Cx<'_> {
    /// Whether `e` waits behind the rows before it: it is the error of a row
    /// ([`is_row_error`]) and the transaction goes on. An error that ended it,
    /// as the failure of a statement that a procedure ran, stops the statement
    /// at once: the rows before it can be read no more.
    pub(super) fn is_of_row(&self, e: &Error) -> bool {
        self.tx.is_active() && is_row_error(e)
    }
}
