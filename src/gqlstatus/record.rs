//! GQL-status objects and their diagnostic records (GA08, rmp #591).
//!
//! * **Status object.** A completed request has one primary object and any
//!   number of additional ones ([`Summary::statuses`](crate::Summary)); a
//!   failed one has its error as the primary object, and
//!   [`Error::additional`](crate::Error::additional) gives the others.
//!   [`order`] states which is the primary one.
//! * **Diagnostic record.** The three keys of the standard, `OPERATION`,
//!   `OPERATION_CODE` and `CURRENT_SCHEMA`, and the position in the text,
//!   Neo4j's `_position`. It never holds the text of the statement or a
//!   value (FR-OBS-002).
//! * **Operations.** [`Operation`] names the form of the program's first
//!   activity as it is written. The numbers are lpg's own.
//! * **What is not known** has the default that Bolt states for the record:
//!   an empty name, the code 0 and the schema `/`.

use super::{GqlStatus, Severity};
use crate::error::Position;
use crate::sync::Arc;

/// What a request does: `OPERATION` and `OPERATION_CODE` of its diagnostic
/// records. This table is the only place that states them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Operation {
    /// Not known: the text is no GQL program, or no text was run.
    #[default]
    Unknown,
    /// `SESSION SET`, `SESSION RESET` or `SESSION CLOSE` alone.
    Session,
    /// `START TRANSACTION`, `COMMIT` or `ROLLBACK` without a statement.
    Transaction,
    /// A catalog-modifying statement.
    Catalog,
    /// A data-modifying statement.
    Data,
    /// A query statement.
    Query,
}

impl Operation {
    /// The value of `OPERATION`.
    const fn name(self) -> &'static str {
        match self {
            Operation::Unknown => "",
            Operation::Session => "SESSION COMMAND",
            Operation::Transaction => "TRANSACTION COMMAND",
            Operation::Catalog => "CATALOG-MODIFYING STATEMENT",
            Operation::Data => "DATA-MODIFYING STATEMENT",
            Operation::Query => "QUERY STATEMENT",
        }
    }

    /// The value of `OPERATION_CODE`.
    const fn code(self) -> i32 {
        match self {
            Operation::Unknown => 0,
            Operation::Session => 1,
            Operation::Transaction => 2,
            Operation::Catalog => 3,
            Operation::Data => 4,
            Operation::Query => 5,
        }
    }
}

/// The diagnostic record of a GQL-status object (GA08): where in the request
/// and in the catalog its condition was raised.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DiagnosticRecord {
    pub(crate) operation: Operation,
    pub(crate) schema: Option<Arc<str>>,
    pub(crate) position: Option<Position>,
}

impl DiagnosticRecord {
    /// `OPERATION`: the form of the statement, such as `QUERY STATEMENT`;
    /// empty when it is not known, as for a text with a syntax error.
    #[must_use]
    pub fn operation(&self) -> &'static str {
        self.operation.name()
    }

    /// `OPERATION_CODE`: the number of [`DiagnosticRecord::operation`], which
    /// this crate defines; 0 when it is not known.
    #[must_use]
    pub fn operation_code(&self) -> i32 {
        self.operation.code()
    }

    /// `CURRENT_SCHEMA`: the path of the working schema, such as `/public`:
    /// that of the statement's `AT` clause, else the session's current one.
    /// `/` when the condition was raised outside a request.
    #[must_use]
    pub fn current_schema(&self) -> &str {
        self.schema.as_deref().unwrap_or("/")
    }

    /// The position in the GQL text that the condition refers to, if any.
    #[must_use]
    pub fn position(&self) -> Option<Position> {
        self.position
    }
}

/// A GQL-status object (GA08): a condition and its diagnostic record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusObject {
    pub(crate) status: GqlStatus,
    pub(crate) record: DiagnosticRecord,
}

impl StatusObject {
    /// `status`, with a record that states nothing yet.
    pub(crate) fn new(status: GqlStatus) -> StatusObject {
        StatusObject {
            status,
            record: DiagnosticRecord::default(),
        }
    }

    /// The condition.
    #[must_use]
    pub fn status(&self) -> GqlStatus {
        self.status
    }

    /// The standard description of the condition
    /// ([`GqlStatus::description`]).
    #[must_use]
    pub fn description(&self) -> String {
        self.status.description()
    }

    /// The diagnostic record.
    #[must_use]
    pub fn record(&self) -> &DiagnosticRecord {
        &self.record
    }
}

/// The status objects of a statement that completed with `outcome` and
/// raised `warnings`, the primary one first: no data comes before a warning,
/// and a warning before success, as in Neo4j's result summary. This is the
/// only place that orders them.
pub(crate) fn order(outcome: GqlStatus, warnings: &[GqlStatus]) -> Vec<StatusObject> {
    let rank = |s: &GqlStatus| match s.severity() {
        Severity::Exception => 0,
        Severity::NoData => 1,
        Severity::Warning => 2,
        Severity::Success => 3,
        Severity::Informational => 4,
    };
    let mut all: Vec<GqlStatus> = std::iter::once(outcome)
        .chain(warnings.iter().copied())
        .collect();
    all.sort_by_key(rank);
    all.into_iter().map(StatusObject::new).collect()
}
