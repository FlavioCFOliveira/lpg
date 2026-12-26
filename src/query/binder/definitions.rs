//! What a statement defines once: the binding variable definitions of a
//! procedure body (GP05-GP13, GP17, rmp #584) and the session parameters
//! (GS01-GS03, GS10-GS14, rmp #583). Both have the same initialisers.
//!
//! The definitions of a body are evaluated in order, before its first
//! statement, each over the ones before it: once for the statement, or, in
//! the body of a `CALL { … }` or of a nested query, once per row that the
//! body runs for. A body in braces after a `NEXT` runs once for all the rows
//! before it, so its definitions read none of their variables: 42002. A
//! definition is not a column of the rows, so it is visible
//! in the whole body, past a `NEXT` and an aggregation, and `RETURN *` does
//! not return it.
//!
//! The order and the scope follow tamnd/zu @ a821319
//! `crates/zu-query/src/binder.rs` `bind_bindings` (Apache-2.0), where a
//! definition may read no row.

use super::Binder;
use super::statements::rule;
use crate::error::Error;
use crate::query::ast;
use crate::query::bound::{Part, Project, SessionCmd, Ty, VarKind};
use crate::query::expr::typed::Conversion;
use crate::query::expr::{Expr, Slot};
use crate::query::features::gate;
use crate::query::span::{OptSpanned, Spanned};
use crate::sync::Arc;

/// The features of one kind of initialiser: the kind itself, a simple
/// expression or a reference, and a subquery.
type Codes = [&'static str; 3];

/// The initialiser of a definition.
enum Init<'a> {
    Graph(&'a Spanned<ast::TypedGraphInitializer>),
    Table(&'a Spanned<ast::TypedBindingTableInitializer>),
    Value(&'a Spanned<ast::TypedValueInitializer>),
}

impl Binder<'_> {
    /// Binds the definitions `defs` at the start of a procedure body. They
    /// are visible until the caller cuts [`Binder::constants`] back.
    pub(super) fn bind_definitions(
        &mut self,
        defs: &[Spanned<ast::BindingVariableDef>],
    ) -> Result<(), Error> {
        if defs.is_empty() {
            return Ok(());
        }
        let one = self.one_row();
        let mut items = Vec::with_capacity(defs.len());
        for Spanned(d, span) in defs {
            items.push(self.at(*span, |b| b.bind_definition(d, one))?);
        }
        self.parts.push(Part::Define(items));
        Ok(())
    }

    /// Whether the pipeline being bound has one row so far: that of the
    /// statement, or the one that its body runs for.
    pub(super) fn one_row(&self) -> bool {
        !self.many && self.parts.iter().all(|p| matches!(p, Part::Define(_)))
    }

    /// The definition `d`, which reads the visible variables if `rows` holds.
    fn bind_definition(
        &mut self,
        d: &ast::BindingVariableDef,
        rows: bool,
    ) -> Result<(Slot, Expr), Error> {
        gate("GP17")?;
        let (name, init, codes): (_, _, Codes) = match d {
            ast::BindingVariableDef::Graph(d) => {
                (&d.name, Init::Graph(&d.init), ["GP11", "GP12", "GP13"])
            }
            ast::BindingVariableDef::BindingTable(d) => {
                (&d.name, Init::Table(&d.init), ["GP08", "GP09", "GP10"])
            }
            ast::BindingVariableDef::Value(d) => {
                (&d.name, Init::Value(&d.init), ["GP05", "GP06", "GP07"])
            }
        };
        let e = if rows {
            self.bind_init(&init, codes)?
        } else {
            let scope = std::mem::take(&mut self.scope);
            let e = self.bind_init(&init, codes);
            self.scope = scope;
            e?
        };
        let Spanned(name, span) = name;
        if self.taken(name) {
            return Err(self.locate(
                rule(&format!("the variable '{name}' is already bound")),
                *span,
            ));
        }
        let slot = self.slot(name, VarKind::Value, Ty::Any, None);
        self.note_graph(slot, &e);
        self.constants.push((name.clone(), slot));
        Ok((slot, e))
    }

    /// The value of an initialiser, assigned to its declared type.
    fn bind_init(&mut self, init: &Init<'_>, [kind, simple, query]: Codes) -> Result<Expr, Error> {
        gate(kind)?;
        let (ty, e): (&OptSpanned<ast::ValueType>, Expr) = match init {
            Init::Graph(Spanned(i, _)) => (
                &i.value_type,
                self.at(i.init.1, |b| b.graph_value(&i.init.0))?,
            ),
            Init::Table(Spanned(i, _)) => (
                &i.value_type,
                self.at(i.init.1, |b| b.table_value(&i.init.0))?,
            ),
            Init::Value(Spanned(i, _)) => (&i.value_type, self.bind_value(&i.init)?),
        };
        gate(if e.has_subquery() { query } else { simple })?;
        let Some(Spanned(t, span)) = ty else {
            return Ok(e);
        };
        let t = self.at(*span, |b| b.value_type(t))?;
        Ok(Expr::Convert(Box::new(e), Conversion::Assign, Arc::new(t)).fold())
    }

    /// The definition that `name` means, where no variable of the rows has
    /// that name.
    pub(super) fn constant(&self, name: &str) -> Option<Slot> {
        self.constants
            .iter()
            .rev()
            .find(|(n, _)| &**n == name)
            .map(|(_, s)| *s)
    }

    /// Whether `name` cannot be declared: a variable or a definition has it.
    pub(super) fn taken(&self, name: &str) -> bool {
        self.lookup(name).is_some() || self.constant(name).is_some()
    }

    /// `SESSION SET … $p = …`: the command, and its value as another column of
    /// the program's query ([`Binder::session_values`]). `None` when `IF NOT
    /// EXISTS` finds the parameter: its value is then not evaluated.
    pub(super) fn bind_session_parameter(
        &mut self,
        p: &ast::SessionSetParameter,
    ) -> Result<Option<SessionCmd>, Error> {
        let (init, codes): (_, Codes) = match &p.kind {
            ast::SessionSetParameterKind::Graph(i) => (Init::Graph(i), ["GS01", "GS12", "GS12"]),
            ast::SessionSetParameterKind::BindingTable(i) => {
                (Init::Table(i), ["GS02", "GS13", "GS10"])
            }
            ast::SessionSetParameterKind::Value(i) => (Init::Value(i), ["GS03", "GS14", "GS11"]),
        };
        let e = self.bind_init(&init, codes)?;
        let name = &p.name.0;
        if p.if_not_exists
            && (self.session.params.get(name).is_some() || self.session_value(name).is_some())
        {
            return Ok(None);
        }
        let column = self.session_values.len();
        let slot = self.slot(name, VarKind::Value, Ty::Any, None);
        self.note_graph(slot, &e);
        self.session_values.push((name.clone(), slot, e));
        Ok(Some(SessionCmd::Parameter {
            name: name.clone(),
            column,
        }))
    }

    /// The value that an earlier command of this program gives `name`, and its
    /// slot: a later one reads it, and no parameter of the request or of the session.
    pub(super) fn session_value(&self, name: &str) -> Option<(Slot, &Expr)> {
        self.session_values
            .iter()
            .rev()
            .find(|(n, ..)| &**n == name)
            .map(|(_, s, e)| (*s, e))
    }

    /// `$name`: its value, if an earlier command of this program sets it. It
    /// is read from its slot, not copied: `$a = $a + $a`, thirty times over,
    /// would be an expression of 2^30 nodes.
    pub(super) fn parameter(&mut self, name: &str) -> Expr {
        match self.session_value(name) {
            Some((_, Expr::Lit(v))) => Expr::Lit(v.clone()),
            Some((slot, _)) => Expr::Const(slot),
            None => Expr::Param(self.param(name)),
        }
    }

    /// Makes the query whose one row holds the values of the session
    /// parameters set, a column each. They are evaluated in order, each over
    /// the ones before it, as the definitions of a body.
    pub(super) fn bind_session_values(&mut self) {
        let mut items = Vec::with_capacity(self.session_values.len());
        let mut values = Vec::with_capacity(self.session_values.len());
        for (name, value, e) in std::mem::take(&mut self.session_values) {
            values.push((value, e));
            let slot = self.slot(&name, VarKind::Value, Ty::Any, None);
            items.push((slot, Expr::Const(value)));
            self.columns.push((name, slot));
        }
        self.top_constants = values.iter().map(|(s, _)| *s).collect();
        self.parts.push(Part::Define(values));
        self.parts.push(Part::Project(Project {
            output: items.iter().map(|(s, _)| *s).collect(),
            items,
            aggregates: Vec::new(),
            post: Vec::new(),
            distinct: false,
            having: None,
        }));
    }
}
