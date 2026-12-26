//! The expressions over a declared type (rmp #555, #567): `IS TYPED`
//! (GA06), `CAST` (GA05), and the assignment to a site of a declared type.

use std::collections::BTreeSet;

use jiff::Timestamp;

use super::{Env, admit, internal};
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::graph_type::GraphType;
use crate::sync::Arc;
use crate::types::cast::{self, RowChange, Site};
use crate::types::record::value_size;
use crate::types::value_type::{Elements, ValueType};
use crate::types::{Table, Value};

/// How a value goes to a declared type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Conversion {
    /// `CAST(x AS type)`.
    Cast,
    /// The assignment to a variable, a parameter or a column declared with
    /// the type ([`cast::assign`]).
    Assign,
}

/// What a declared type reads and needs, from the environment of an
/// expression.
pub(crate) struct InGraph<'a>(pub(crate) &'a mut dyn Env);

impl Elements for InGraph<'_> {
    fn has_labels(&mut self, el: &Value, labels: &BTreeSet<String>) -> Result<bool, Error> {
        if labels.is_empty() {
            return Ok(true);
        }
        let kind = match el {
            Value::Edge(_) => TokenKind::EdgeType,
            _ => TokenKind::Label,
        };
        let tokens = self.0.tokens(el)?;
        Ok(labels.iter().all(|l| {
            self.0
                .token(kind, l)
                .is_some_and(|token| tokens.contains(&token))
        }))
    }
    fn property_named(&mut self, el: &Value, name: &str) -> Result<Value, Error> {
        match self.0.token(TokenKind::PropertyKey, name) {
            Some(k) => self.0.property(el, k),
            None => Ok(Value::Null),
        }
    }
    fn ends(&mut self, edge: &Value) -> Result<Option<(u64, u64, bool)>, Error> {
        let directed = self.0.is_directed(edge)?;
        Ok(self.0.endpoints(edge)?.map(|(a, b)| (a, b, directed)))
    }
    fn graph_type(&mut self, id: u64) -> Result<Option<GraphType>, Error> {
        self.0.graph_type(id)
    }
    fn passing(&mut self, bytes: u64) -> Result<(), Error> {
        self.0.charge(bytes)
    }
    fn passed(&mut self, bytes: u64) {
        self.0.uncharge(bytes);
    }
}

impl Site for InGraph<'_> {
    fn charge(&mut self, bytes: u64) -> Result<(), Error> {
        self.0.charge(bytes)
    }
    fn truncated(&mut self) {
        self.0.warn(codes::C01004);
    }
    fn now(&self) -> Timestamp {
        self.0.now()
    }
    fn zone(&self) -> Result<crate::types::temporal::Zone, Error> {
        self.0
            .zone()
            .cloned()
            .ok_or_else(|| internal("a time zone read without a session"))
    }
    fn table(&mut self, t: &Arc<Table>, change: &mut RowChange<'_>) -> Result<Arc<Table>, Error> {
        self.0
            .change_table(t, &mut |row, env| change(row, &mut InGraph(env)))
    }
}

/// Counts the walk of a value whose size is not fixed for the statement's
/// status check.
fn walk(v: &Value, env: &mut dyn Env) -> Result<(), Error> {
    match v {
        Value::List(_) | Value::Record(_) | Value::String(_) | Value::Bytes(_) => {
            env.walk(value_size(v))
        }
        _ => Ok(()),
    }
}

/// `v IS [NOT] TYPED t`.
///
/// # Errors
///
/// Those of `env`.
pub(crate) fn typed(
    v: &Value,
    not: bool,
    t: &ValueType,
    env: &mut dyn Env,
) -> Result<Value, Error> {
    walk(v, env)?;
    Ok(Value::Bool(t.contains(v, &mut InGraph(env))? != not))
}

/// `v` converted to `t`.
///
/// # Errors
///
/// Those of [`cast::cast`] and [`cast::assign`]; 22N11 and those of
/// [`Env::check_size`] for a list or a record past the limits of a value.
pub(crate) fn convert(
    v: Value,
    how: Conversion,
    t: &ValueType,
    env: &mut dyn Env,
) -> Result<Value, Error> {
    walk(&v, env)?;
    let v = match how {
        Conversion::Cast => cast::cast(v, t, &mut InGraph(env))?,
        Conversion::Assign => cast::assign(v, t, &mut InGraph(env))?,
    };
    match v {
        // The strings of a list or a record can have become longer.
        Value::List(_) | Value::Record(_) => admit(v, env),
        v => Ok(v),
    }
}
