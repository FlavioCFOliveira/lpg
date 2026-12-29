//! The GQL front end as separate steps (TS-19, TS-20; rmp #122): parse,
//! bind and plan, the steps a statement runs before execution
//! (`query::exec::prepare`).
//!
//! Parsing needs nothing. Binding and planning read the catalog and the
//! index definitions in a transaction, so, as [`super::algo`], they run
//! inside an application procedure ([`crate::proc`]), in the caller's
//! transaction: the procedure's [`ReadContext`] is passed to each step.

use crate::error::Error;
use crate::gqlstatus::codes;
use crate::proc::ReadContext;
use crate::query::bound::Body;
use crate::query::{ast, binder, bound, parser, plan};
use crate::types::Value;

/// A parsed program.
#[derive(Debug, Clone)]
pub struct Parsed {
    text: String,
    ast: ast::Program,
}

impl Parsed {
    /// A text form of the syntax tree, for a result check.
    #[must_use]
    pub fn shape(&self) -> String {
        format!("{:?}", self.ast)
    }
}

/// Parses `text` (TS-19).
///
/// # Errors
///
/// The syntax errors of the text (42001 and others).
pub fn parse(text: &str) -> Result<Parsed, Error> {
    Ok(Parsed {
        text: text.to_owned(),
        ast: parser::parse_program(text)?,
    })
}

/// Parses `text` and drops the tree: the parse step alone, without the
/// copy of the text [`parse`] keeps.
///
/// # Errors
///
/// As [`parse`].
pub fn parse_only(text: &str) -> Result<(), Error> {
    parser::parse_program(text).map(drop)
}

/// A bound program.
#[derive(Debug, Clone)]
pub struct Bound(bound::Program);

impl Bound {
    /// A text form of the bound program, for a result check.
    #[must_use]
    pub fn shape(&self) -> String {
        format!("{:?}", self.0)
    }
}

/// Binds `parsed` in the caller's transaction, for the caller's session
/// (TS-19 binding: names resolved against the catalog, types checked).
///
/// # Errors
///
/// The binder's errors (42001, 42002, 42000, 42N08 and others).
pub fn bind(cx: &mut ReadContext<'_>, parsed: &Parsed) -> Result<Bound, Error> {
    Ok(Bound(binder::bind(
        &parsed.text,
        &parsed.ast,
        &mut *cx.tx,
        &cx.st.session,
        &Default::default(),
    )?))
}

/// A planned statement.
#[derive(Debug, Clone)]
pub struct Planned(plan::Plan);

impl Planned {
    /// A text form of the plan, for a result check.
    #[must_use]
    pub fn shape(&self) -> String {
        format!("{:?}", self.0)
    }
}

/// Plans the query of `bound` in the caller's transaction (TS-20), with
/// `params` as the statement's parameter values.
///
/// # Errors
///
/// 22N11 for a program that is no query (a catalog statement or a session
/// command); 42002 for a parameter not given; storage errors of the index
/// definitions read.
pub fn plan(
    cx: &mut ReadContext<'_>,
    bound: &Bound,
    params: &crate::Parameters,
) -> Result<Planned, Error> {
    let Some(Body::Query(q)) = &bound.0.body else {
        return Err(Error::new(
            codes::C22N11,
            "invalid argument: only a query or data-modifying statement is planned",
        ));
    };
    let mut values: Vec<Value> = Vec::with_capacity(q.params.len());
    for name in &q.params {
        match params.get(&**name) {
            Some(v) => values.push(v.clone()),
            None => {
                return Err(Error::new(
                    codes::C42002,
                    format!("invalid reference: the parameter ${name} is not given"),
                ));
            }
        }
    }
    Ok(Planned(plan::plan(q, cx.tx, &values)?))
}
