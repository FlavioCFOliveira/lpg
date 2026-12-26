//! Binding tables and graphs as procedure arguments (GP14, GP15; rmp #586).
//!
//! A table reaches a routine as [`Value::Table`], and the routine reads it row
//! by row ([`ReadContext::rows`]), so that a table that was spilled is never
//! in memory whole. A graph reaches it as [`Value::Graph`], on which it runs
//! statements in the caller's transaction ([`ReadContext::query_on`],
//! [`WriteContext::execute_on`]).

use std::collections::BTreeMap;

use super::{Kind, Parameter, ReadContext, Signature, WriteContext};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::exec::{Cx, run_nested};
use crate::query::expr::{invalid_type, type_name};
use crate::storage::memory::Reservation;
use crate::sync::Arc;
use crate::types::table::{READER_MEMORY, Reader};
use crate::types::{Table, Value};

/// The rows of a binding table, in order, each with one value per column
/// ([`ReadContext::rows`]).
///
/// It holds the table and no part of the call's context, so the rows that a
/// procedure returns can be made from it as they are asked for. It ends after
/// its first error.
#[derive(Debug)]
pub struct TableRows {
    reader: Reader,
    /// The memory of a row longer than the reader's buffer.
    long: Reservation,
    ended: bool,
}

impl Iterator for TableRows {
    type Item = Result<Vec<Value>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.ended {
            return None;
        }
        let long = &mut self.long;
        let row = self.reader.row(&mut |bytes| {
            let more = bytes.saturating_sub(long.bytes());
            if long.try_extend(more) {
                return Ok(());
            }
            Err(crate::storage::error::Error::MemoryLimit { requested: more }.into())
        });
        self.ended = !matches!(row, Ok(Some(_)));
        row.transpose()
    }
}

impl ReadContext<'_> {
    /// The rows of the table `table`, an argument of the call or another one.
    /// [`Table::columns`] names the values of each row: the columns have the
    /// order of the caller's table, not that of the parameter's type.
    ///
    /// The values of a row are not counted towards the memory cap: a routine
    /// that keeps them reserves their memory ([`ReadContext::reserve`]).
    ///
    /// # Errors
    ///
    /// 51N72 when the memory cap refuses the buffer of a table that was
    /// spilled; 51N73 beyond the transaction's memory limit. Each row can fail
    /// with these too, with 50N00 for an I/O error, and with the error of a
    /// damaged file.
    pub fn rows(&mut self, table: &Arc<Table>) -> Result<TableRows, Error> {
        if table.in_file() {
            self.reserve(READER_MEMORY as u64)?;
        }
        Ok(TableRows {
            long: self.tx.engine().core().pool.reserve(0)?,
            reader: Reader::new(table.clone()),
            ended: false,
        })
    }

    /// As [`ReadContext::query`], with the graph `graph`, a [`Value::Graph`],
    /// as the current graph of the statement.
    ///
    /// # Errors
    ///
    /// 22G03 if `graph` is no graph; 22G11 if the graph was dropped; those of
    /// [`ReadContext::query`].
    pub fn query_on(
        &mut self,
        graph: &Value,
        gql: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<Vec<Vec<Value>>, Error> {
        let id = self.graph(graph)?;
        run_nested(gql, self.tx, self.st, params, Some(id), true)
    }

    fn graph(&mut self, graph: &Value) -> Result<u64, Error> {
        match graph {
            Value::Graph(id) => {
                crate::query::exec::stored_graph(self.tx, *id)?;
                Ok(*id)
            }
            v => Err(invalid_type(&format!(
                "a statement on a graph that is {}",
                type_name(v)
            ))),
        }
    }
}

impl WriteContext<'_> {
    /// As [`WriteContext::execute`], with the graph `graph`, a
    /// [`Value::Graph`], as the current graph of the statement.
    ///
    /// # Errors
    ///
    /// 22G03 if `graph` is no graph; 22G11 if the graph was dropped; those of
    /// [`WriteContext::execute`].
    pub fn execute_on(
        &mut self,
        graph: &Value,
        gql: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<Vec<Vec<Value>>, Error> {
        let id = self.read.graph(graph)?;
        run_nested(gql, self.read.tx, self.read.st, params, Some(id), false)
    }
}

/// The error of an argument for `p` that is not one of its kind.
fn wrong(p: &Parameter, cause: Error) -> Error {
    let kind = match p.kind {
        Kind::Value => "a value, not a graph or a binding table",
        Kind::Table(_) => "a binding table of the parameter's type",
        Kind::Graph => "a graph",
    };
    Error::new(
        codes::C22N11,
        format!("invalid argument: the argument {} must be {kind}", p.name),
    )
    .caused_by(cause)
}

/// The argument for `p`, evaluated to `v`, if it is one of its kind. The
/// caller's principal must have the action `READ` on a graph; `asked` has the
/// graphs that this operator has asked about.
///
/// # Errors
///
/// 22N11, with the cause 22G03 or 22004, for an argument of another kind;
/// 22G11 for a graph that was dropped; 42NFF for one that the principal may
/// not read; the error of `v`.
pub(crate) fn accept(
    cx: &mut Cx<'_>,
    p: &Parameter,
    v: Result<Value, Error>,
    asked: &mut Vec<u64>,
) -> Result<Value, Error> {
    let typed = p.kind != Kind::Value;
    let v = v.map_err(|e| {
        if typed && [codes::C22G03, codes::C22004].contains(&e.status()) {
            wrong(p, e)
        } else {
            e
        }
    })?;
    match (&p.kind, &v) {
        (Kind::Table(_), Value::Table(_)) => {}
        (Kind::Graph, Value::Graph(id)) => {
            if !asked.contains(id) {
                crate::query::exec::stored_graph(cx.tx, *id)?;
                crate::query::exec::may_read(cx, *id)?;
                asked.push(*id);
            }
        }
        (Kind::Table(_) | Kind::Graph, Value::Null) if p.default == Some(Value::Null) => {}
        (Kind::Value, Value::Graph(_) | Value::Table(_)) | (Kind::Table(_) | Kind::Graph, _) => {
            return Err(wrong(
                p,
                invalid_type(&format!("an argument of {}", type_name(&v))),
            ));
        }
        (Kind::Value, _) => {}
    }
    Ok(v)
}

/// Checks the types that the parameters of `sig` name, as far as their text
/// shows it.
///
/// # Errors
///
/// 22N11 for a text that is no value type, a table column named twice, or a
/// default that is a graph or a binding table.
pub(super) fn check(sig: &Signature) -> Result<(), Error> {
    let bad = |what: String| Error::new(codes::C22N11, format!("invalid argument: {what}"));
    for p in &sig.params {
        if p.default
            .as_ref()
            .is_some_and(crate::query::exec::table::holds_reference)
        {
            return Err(bad(format!(
                "the default of the parameter {} is or holds a graph or a binding table",
                p.name
            )));
        }
        let Kind::Table(columns) = &p.kind else {
            continue;
        };
        for (i, (column, text)) in columns.iter().enumerate() {
            if columns[..i].iter().any(|(c, _)| c == column) {
                return Err(bad(format!(
                    "the parameter {} has two columns {column}",
                    p.name
                )));
            }
            crate::query::parser::parse_value_type(text, None).map_err(|e| {
                bad(format!(
                    "the type of the column {column} of the parameter {} is no value type",
                    p.name
                ))
                .caused_by(e)
            })?;
        }
    }
    Ok(())
}
