//! Binding of query and data-modifying statements: linear composition,
//! `MATCH`, `RETURN`, `SELECT`, `ORDER BY`, `INSERT`, `SET`, `REMOVE`
//! (rmp #43).

use super::Binder;
use super::compose::Chain;
use super::expr::ExprCtx;
use super::projection::Clauses;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::ast;
use crate::query::bound::{Name, Part, Project, RemoveItem, SetItem, Ty, VarKind};
use crate::query::expr::typed::Conversion;
use crate::query::expr::{Expr, Slot};
use crate::query::features::gate;
use crate::query::span::Spanned;
use crate::sync::Arc;

/// A 42000 error: a syntax or access rule the statement breaks.
pub(super) fn rule(what: &str) -> Error {
    Error::new(
        codes::C42000,
        format!("syntax error or access rule violation: {what}"),
    )
}

impl Binder<'_> {
    pub(super) fn bind_composite(&mut self, q: &ast::CompositeQueryExpr) -> Result<(), Error> {
        // A query allows only reads (a read-write procedure fails, rmp #50).
        let outer = std::mem::replace(&mut self.reads_only, true);
        let r = self.bind_composite_inner(q);
        self.reads_only = outer;
        r
    }

    /// Binds a chain of set operators. A row has a column for each slot of
    /// the statement, so the operands after the first use the same slots: a
    /// row of a chain of 1 000 operands has not 1 000 columns.
    fn bind_composite_inner(&mut self, q: &ast::CompositeQueryExpr) -> Result<(), Error> {
        let (first, rest) = match q {
            ast::CompositeQueryExpr::Primary(lq) => return self.bind_linear_query(lq),
            ast::CompositeQueryExpr::Conjunction { first, rest } => (first, rest),
        };
        let op = self.conjunction(rest.iter().map(|(c, _)| c))?;
        let scope = self.scope.clone();
        let mut chain = Chain::new(op, self.operand(|b| b.bind_linear_query(first))?);
        let start = self.next;
        let mut end = start;
        for (conjunction, right) in rest {
            self.scope.clone_from(&scope);
            self.next = start;
            // The slot that the operand before this one gave to the elements of
            // a group variable of the rows before the chain is not theirs here.
            for g in self.groups.values_mut() {
                g.element = g.element.filter(|e| *e < start);
            }
            let mut right = self.operand(|b| b.at(right.1, |b| b.bind_linear_query(&right.0)))?;
            let names = self.slots[start..self.next].iter().map(|i| i.name.clone());
            right.names = (start, names.collect());
            end = end.max(self.next);
            self.add_operand(conjunction.1, &mut chain, right)?;
        }
        self.next = end;
        self.composed(chain);
        Ok(())
    }

    fn use_graph(&mut self, g: &Spanned<ast::GraphExpr>) -> Result<(), Error> {
        self.at(g.1, |b| {
            gate("GQ01")?;
            b.current_graph = b.resolve_graph_expr(&g.0)?;
            Ok(())
        })
    }

    fn bind_linear_query(&mut self, lq: &ast::LinearQueryStatement) -> Result<(), Error> {
        match lq {
            ast::LinearQueryStatement::Focused(f) => match f {
                ast::FocusedLinearQueryStatement::Parts { parts, result } => {
                    let graph = self.current_graph;
                    for Spanned(part, _) in parts {
                        // The parts are siblings: `CURRENT_GRAPH` is not
                        // the graph of the part before.
                        self.current_graph = graph;
                        self.use_graph(&part.use_graph)?;
                        for Spanned(s, span) in &part.statements {
                            self.at(*span, |b| b.bind_simple_query(s))?;
                        }
                    }
                    self.at(result.1, |b| b.bind_result(&result.0))
                }
                ast::FocusedLinearQueryStatement::Result { use_graph, result } => {
                    self.use_graph(use_graph)?;
                    self.at(result.1, |b| b.bind_result(&result.0))
                }
                ast::FocusedLinearQueryStatement::Nested { use_graph, query } => {
                    self.use_graph(use_graph)?;
                    self.at(query.1, |b| b.bind_nested(&query.0))
                }
                ast::FocusedLinearQueryStatement::Select(s) => self.bind_select(s),
            },
            ast::LinearQueryStatement::Ambient(a) => match a {
                ast::AmbientLinearQueryStatement::Parts { statements, result } => {
                    for Spanned(s, span) in statements {
                        self.at(*span, |b| b.bind_simple_query(s))?;
                    }
                    self.at(result.1, |b| b.bind_result(&result.0))
                }
                ast::AmbientLinearQueryStatement::Nested(p) => {
                    self.at(p.1, |b| b.bind_nested(&p.0))
                }
            },
        }
    }

    /// A nested query or data-modifying procedure, bound inline: its
    /// statements continue the pipeline and its result becomes the scope.
    pub(super) fn bind_nested(&mut self, p: &ast::Procedure) -> Result<(), Error> {
        self.bind_body(p, false)
    }

    /// The body of a nested procedure. `called`: it is the body of a `CALL`,
    /// whose statements may be a `CALL` alone and catalog-modifying ones
    /// ([`Binder::bind_block_statement`]).
    pub(super) fn bind_body(&mut self, p: &ast::Procedure, called: bool) -> Result<(), Error> {
        self.at_schema(p.at.as_ref(), |b| {
            let outside = b.constants.len();
            let r = b
                .bind_definitions(&p.binding_variable_defs)
                .and_then(|()| b.bind_block(p, called));
            b.constants.truncate(outside);
            r
        })
    }

    /// Runs `f`, the binding of a procedure body, with the schema of its
    /// `AT` clause as the current one (GP16): the relative catalog names of
    /// the body, nested ones included, resolve in it.
    pub(super) fn at_schema<T>(
        &mut self,
        at: Option<&Spanned<ast::SchemaRef>>,
        f: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let outer = self.current_schema;
        if let Some(Spanned(r, span)) = at {
            self.current_schema = self.at(*span, |b| {
                gate("GP16")?;
                b.resolve_schema(r)
            })?;
        }
        let mut r = f(self);
        // The working schema of the failure (GA08).
        if at.is_some()
            && let Err(e) = r
        {
            r = Err(match self.schema_text() {
                Ok(schema) => e.in_schema(&schema),
                Err(_) => e,
            });
        }
        self.current_schema = outer;
        r
    }

    /// The nested query specification of `what`, which holds only query
    /// statements (ISO/IEC 39075 `<nested query specification>`): the parser
    /// accepts any procedure there, so one that modifies data, at any depth,
    /// fails with 42000 here (rmp #440).
    pub(super) fn bind_query_body(&mut self, p: &ast::Procedure, what: &str) -> Result<(), Error> {
        let outer = std::mem::replace(&mut self.writes, false);
        let r = self.bind_nested(p);
        let wrote = std::mem::replace(&mut self.writes, outer);
        r?;
        if wrote {
            return Err(rule(&format!(
                "{what} may not modify data: its nested query is a query"
            )));
        }
        Ok(())
    }

    /// A statement block (`GQL.g4` `statementBlock: statement
    /// nextStatement*`; GQ20, rmp #203): the statements continue one
    /// pipeline over one frame, as linear composition does. After each
    /// statement, its result columns become the only visible variables of
    /// the next ([`Binder::next_scope`]). `procedure`: the block is the
    /// program or the body of a `CALL`, not a nested query or data-modifying
    /// procedure, so its first statement may be a catalog-modifying one.
    pub(super) fn bind_block(&mut self, p: &ast::Procedure, procedure: bool) -> Result<(), Error> {
        self.bind_block_statement(&p.statement, procedure, procedure)?;
        let mut last = &p.statement;
        for Spanned(n, span) in &p.next_statements {
            self.at(*span, |b| {
                gate("GQ20")?;
                if modifies_catalog(last) && modifies_catalog(&n.statement) {
                    return Err(rule("two catalog-modifying statements joined by NEXT"));
                }
                b.next_scope(n.yield_clause.as_ref())?;
                if modifies_catalog(&n.statement) {
                    // It runs once, whatever the rows of the statement
                    // before it.
                    b.unit_table();
                }
                b.bind_block_statement(&n.statement, true, procedure)
            })?;
            last = &n.statement;
        }
        Ok(())
    }

    /// One statement of a block. A lone `CALL`, which the parser reads as
    /// a catalog-modifying statement (TS-19 Ambiguities), is bound as a
    /// procedure call whose result is the columns it yields when
    /// `lone_call` holds (the first statement of the program or of the body
    /// of a `CALL`, and every statement after `NEXT`).
    ///
    /// Another catalog-modifying statement stands in the program and in the
    /// body of a `CALL` (`catalog`), alone or joined by `NEXT` to statements
    /// that read or modify data (GP18), and fails with 42000 in any other
    /// nested procedure. `NEXT` does not join two of them, which are written
    /// one after the other: opengql/tck `Create1.feature` [9] expects 42000
    /// for `CREATE SCHEMA /foo NEXT CREATE SCHEMA /fee` (DECISION 1707 on
    /// rmp #203).
    fn bind_block_statement(
        &mut self,
        Spanned(st, span): &Spanned<ast::Statement>,
        lone_call: bool,
        catalog: bool,
    ) -> Result<(), Error> {
        self.unit_result = false;
        // `USE` ends with its statement: the one after `NEXT` reads the
        // current graph of the body again.
        let graph = self.current_graph;
        let r = self.at(*span, |b| match st {
            ast::Statement::Query(q) => b.bind_composite(q),
            ast::Statement::Data(d) => b.bind_data(d),
            ast::Statement::Catalog(list) if (lone_call || list.len() > 1) && only_calls(list) => {
                b.bind_calls(list)
            }
            ast::Statement::Catalog(list) if catalog => b.bind_catalog_list(list),
            ast::Statement::Catalog(_) => Err(rule(
                "a catalog-modifying statement inside a nested query or data-modifying procedure",
            )),
        });
        self.current_graph = graph;
        r
    }

    /// Catalog-modifying statements as parts of a pipeline: they and the
    /// procedures called among them run in order, each once, and give no
    /// result.
    pub(super) fn bind_catalog_list(
        &mut self,
        list: &[Spanned<ast::CatalogModifyingStatement>],
    ) -> Result<(), Error> {
        // A statement of the list sees no result of a call before it.
        let scope = self.scope.clone();
        let mut called = false;
        for Spanned(c, span) in list {
            if std::mem::take(&mut called) {
                self.unit_table();
                self.scope.clone_from(&scope);
            }
            if let ast::CatalogModifyingStatement::Call(c) = c {
                self.at(*span, |b| b.bind_call(c, true))?;
                called = true;
                continue;
            }
            let op = self
                .at(*span, |b| b.bind_catalog(c))
                .map_err(crate::query::bound::catalog_failure)?;
            let (path, there) = op.changes();
            self.touched.insert(path.to_vec(), there);
            match self.parts.last_mut() {
                Some(Part::Catalog(ops)) => ops.push(op),
                _ => self.parts.push(Part::Catalog(vec![op])),
            }
        }
        self.columns.clear();
        Ok(())
    }

    /// One row with no column after the last row so far: a grouping without
    /// keys.
    fn unit_table(&mut self) {
        self.parts.push(Part::Project(Project {
            items: Vec::new(),
            aggregates: Vec::new(),
            post: Vec::new(),
            distinct: false,
            having: Some(Expr::Lit(crate::types::Value::Bool(true))),
            output: Vec::new(),
        }));
    }

    /// The scope after `NEXT [YIELD …]` (GQ20, rmp #203): the previous
    /// statement's result columns, or with `YIELD` only the named ones,
    /// each under its alias if it has one. A name that is not a result
    /// column fails with 42002, a variable yielded twice with 42000. A
    /// previous statement without a result (`FINISH`, a data-modifying
    /// statement without `RETURN`) hands on the unit binding table: one
    /// row with no column, produced by a grouping without keys after its
    /// last row, so its writes all happen first.
    fn next_scope(&mut self, yields: Option<&Spanned<ast::Yield>>) -> Result<(), Error> {
        let incoming = std::mem::take(&mut self.columns);
        // `RETURN NO BINDINGS` hands on its rows, without a column.
        let unit = std::mem::take(&mut self.unit_result);
        if incoming.is_empty() && !unit {
            self.unit_table();
        }
        let scope = match yields {
            None => incoming,
            Some(Spanned(items, _)) => {
                let mut out: Vec<(Box<str>, Slot)> = Vec::new();
                for Spanned(item, span) in items {
                    let Some((_, slot)) = incoming.iter().find(|(n, _)| **n == *item.name.0) else {
                        return Err(self.locate(
                            Error::new(
                                codes::C42002,
                                format!(
                                    "invalid reference: the previous statement has no result column {}",
                                    item.name.0
                                ),
                            ),
                            *span,
                        ));
                    };
                    let var = item.alias.as_ref().map_or(&item.name.0, |a| &a.0);
                    if out.iter().any(|(n, _)| n == var) {
                        return Err(self.locate(
                            rule(&format!("the variable '{var}' is yielded twice")),
                            *span,
                        ));
                    }
                    out.push((var.clone(), *slot));
                }
                out
            }
        };
        self.scope = scope;
        Ok(())
    }

    pub(super) fn bind_data(&mut self, d: &ast::LinearDataModifyingStatement) -> Result<(), Error> {
        if let Some(g) = &d.use_graph {
            self.use_graph(g)?;
        }
        match &d.body {
            ast::DataModifyingBody::Statements { statements, result } => {
                for Spanned(s, span) in statements {
                    self.at(*span, |b| match s {
                        ast::SimpleDataAccessingStatement::Query(q) => b.bind_simple_query(q),
                        ast::SimpleDataAccessingStatement::Modifying(m) => b.bind_modifying(m),
                    })?;
                }
                if let Some(Spanned(r, span)) = result {
                    self.at(*span, |b| b.bind_result(r))?;
                }
                Ok(())
            }
            ast::DataModifyingBody::Nested(p) => self.at(p.1, |b| b.bind_nested(&p.0)),
        }
    }

    fn bind_simple_query(&mut self, s: &ast::SimpleQueryStatement) -> Result<(), Error> {
        match s {
            ast::SimpleQueryStatement::Match(m) => self.bind_match(m, false),
            ast::SimpleQueryStatement::Let(defs) => self.bind_let(defs),
            ast::SimpleQueryStatement::For(f) => self.bind_for(f),
            ast::SimpleQueryStatement::Filter(c) => {
                // `FILTER [WHERE] condition` (GQ08, rmp #204): keeps the
                // rows for which the condition is TRUE.
                gate("GQ08")?;
                let c = self.bind_condition(c)?;
                self.parts.push(Part::Filter(c));
                Ok(())
            }
            ast::SimpleQueryStatement::OrderByAndPage(o) => {
                self.bind_order_by(&o.order_by)?;
                self.page(o.offset.as_ref(), o.limit.as_ref())
            }
            ast::SimpleQueryStatement::Call(c) => self.bind_call(c, true).map(drop),
        }
    }

    /// `LET x = e, …` (GQ09, rmp #204): each definition binds a new value
    /// variable to its expression, evaluated per row over the variables
    /// visible before the statement, and keeps every visible variable. A
    /// definition does not see the others of its statement (rmp #448).
    /// Each binds to a [`Part::Project`] that adds its one slot and keeps
    /// the row, so later statements read it. A variable already bound
    /// fails with 42000, an aggregate with 42000 (`bind_value`). The
    /// written form `VALUE x = e` is the same; `VALUE x :: type = e` assigns
    /// the value to the type ([`Conversion::Assign`], rmp #568).
    fn bind_let(&mut self, defs: &[Spanned<ast::LetVariableDef>]) -> Result<(), Error> {
        gate("GQ09")?;
        let mut new: Vec<(Box<str>, Slot)> = Vec::new();
        let mut items = Vec::with_capacity(defs.len());
        for Spanned(d, span) in defs {
            self.at(*span, |b| {
                let (name, slot, e) = b.let_definition(d, &new, &mut ExprCtx::plain())?;
                new.push((name, slot));
                items.push((slot, e.fold()));
                Ok(())
            })?;
        }
        // One projection, since no definition reads another: a page after it
        // then keeps all of them from the rows it leaves out (rmp #653).
        self.parts.push(Part::Project(Project {
            output: items.iter().map(|(s, _)| *s).collect(),
            items,
            aggregates: Vec::new(),
            post: Vec::new(),
            distinct: false,
            having: None,
        }));
        self.scope.extend(new);
        Ok(())
    }

    /// The definition `d` of a `LET` that has the variables `new` already: its
    /// variable, a new slot for it and its value, assigned to the declared
    /// type if it has one.
    pub(super) fn let_definition(
        &mut self,
        d: &ast::LetVariableDef,
        new: &[(Box<str>, Slot)],
        ctx: &mut ExprCtx<'_>,
    ) -> Result<(Box<str>, Slot, Expr), Error> {
        let (var, value, ty): (&Spanned<ast::Ident>, &Spanned<ast::Expr>, _) = match d {
            ast::LetVariableDef::Assign { variable, value } => (variable, value, None),
            ast::LetVariableDef::Value(v) => {
                (&v.name, &v.init.0.init, v.init.0.value_type.as_ref())
            }
        };
        let e = self.at(value.1, |b| b.bind_expr(&value.0, ctx))?;
        let name = &var.0;
        if self.taken(name) || new.iter().any(|(n, _)| n == name) {
            return Err(self.locate(
                rule(&format!("the variable '{name}' is already bound")),
                var.1,
            ));
        }
        // An assignment leaves an element as it is.
        let (kind, of, graph) = match &e {
            Expr::Slot(s) => (self.slots[*s].kind, self.slots[*s].ty, self.slots[*s].graph),
            _ => (VarKind::Value, Ty::Any, None),
        };
        let e = match ty {
            None => e,
            Some(t) => {
                let t = self.at(t.1, |b| b.value_type(&t.0))?;
                Expr::Convert(Box::new(e), Conversion::Assign, Arc::new(t))
            }
        };
        let slot = self.slot(name, kind, of, graph);
        self.note(slot, &e);
        Ok((name.clone(), slot, e))
    }

    /// `FOR alias IN source` (GQ10, rmp #172): the source is a value
    /// expression over the visible variables, evaluated per row, whose
    /// value must be a list (ISO BNF `<for item source>`: a list value
    /// expression; a binding table source is GQ23); the alias is a new
    /// value variable. `WITH ORDINALITY` (GQ11) and `WITH OFFSET` (GQ24)
    /// bind another to the position of the element, from 1 or from 0.
    fn bind_for(&mut self, f: &ast::ForStatement) -> Result<(), Error> {
        gate("GQ10")?;
        let source = self.bind_value(&f.source)?;
        let name = &f.alias.0;
        if self.taken(name) {
            return Err(self.locate(
                rule(&format!("the variable '{name}' is already bound")),
                f.alias.1,
            ));
        }
        let alias = self.slot(name, VarKind::Value, Ty::Any, None);
        if self.holds_plain(&source) {
            self.plain.insert(alias);
        }
        self.scope.push((name.clone(), alias));
        let mut position = None;
        if let Some(Spanned(o, span)) = &f.ordinality_or_offset {
            let (code, first) = if o.ordinality {
                ("GQ11", 1)
            } else {
                ("GQ24", 0)
            };
            self.at(*span, |_| gate(code))?;
            let name = &o.variable.0;
            if self.taken(name) {
                return Err(self.locate(
                    rule(&format!("the variable '{name}' is already bound")),
                    o.variable.1,
                ));
            }
            let slot = self.slot(name, VarKind::Value, Ty::Any, None);
            self.plain.insert(slot);
            self.scope.push((name.clone(), slot));
            position = Some((slot, first));
        }
        self.parts.push(Part::For {
            alias,
            source,
            position,
        });
        Ok(())
    }

    /// `OFFSET` and `LIMIT` (GQ12, GQ13, rmp #164): a [`Part::Page`] after
    /// the sort, if either is written. Each is an INT64 literal or a
    /// parameter (ID062: the declared type of a non-negative integer
    /// specification is INT64); a parameter's value is checked when the
    /// statement runs (22G02 if negative, 22G03 unless an INT64).
    fn page(
        &mut self,
        offset: Option<&Spanned<ast::NonNegativeInteger>>,
        limit: Option<&Spanned<ast::NonNegativeInteger>>,
    ) -> Result<(), Error> {
        if offset.is_none() && limit.is_none() {
            return Ok(());
        }
        let mut count = |n: Option<&Spanned<ast::NonNegativeInteger>>, code: &str| {
            n.map(|Spanned(n, span)| {
                self.at(*span, |b| {
                    gate(code)?;
                    Ok(match n {
                        ast::NonNegativeInteger::Integer(i) => {
                            let v = super::expr::unsigned_count(i)?;
                            Expr::Lit(crate::types::Value::Int(v))
                        }
                        ast::NonNegativeInteger::Parameter(p) => b.parameter(p),
                    })
                })
            })
            .transpose()
        };
        let offset = count(offset, "GQ12")?;
        let limit = count(limit, "GQ13")?;
        self.parts.push(Part::Page { offset, limit });
        Ok(())
    }

    /// A `CALL` of a named procedure (GP04; rmp #50, TS-24 Names and
    /// calls): the routine is looked up by its whole dotted name in the
    /// session's registry; a schema part or a reference parameter names no
    /// routine (42N08). A read-write routine fails with 42N02 inside a
    /// query, where only reads are allowed. Arguments fill the parameters
    /// in order, then their defaults. Without `YIELD`, every result column
    /// becomes a variable of its name, but only in a standalone `CALL`:
    /// `in_query` (a `CALL` that is part of a larger statement) without
    /// `YIELD` fails with 42002 and the cause 42N25 when the routine has
    /// result columns, as Neo4j fails it (DECISION 386 on rmp #52).
    pub(super) fn bind_call(
        &mut self,
        c: &ast::CallProcedureStatement,
        in_query: bool,
    ) -> Result<Vec<(Box<str>, Slot)>, Error> {
        let n = match &c.procedure.0 {
            ast::ProcedureCall::Inline(i) => return self.bind_inline_call(i, c.optional),
            ast::ProcedureCall::Named(n) => n,
        };
        gate("GP04")?;
        let text = self.text_of(n.name.1).to_string();
        let no_such = || Error::new(codes::C42N08, format!("no such procedure: {text}"));
        let named;
        let reference = match &n.name.0 {
            ast::ProcedureRef::Parameter(p) => {
                named = ast::ProcedureRef::Object(self.named_object(p, "procedure")?);
                &named
            }
            r => r,
        };
        let name = match reference {
            ast::ProcedureRef::Parameter(_) => return Err(no_such()),
            ast::ProcedureRef::Object(o) => match &o.parent {
                Some(Spanned(p, _)) if p.schema.is_some() => return Err(no_such()),
                Some(Spanned(p, _)) => {
                    let mut parts: Vec<&str> = p.objects.iter().map(|Spanned(i, _)| &**i).collect();
                    parts.push(&o.name.0);
                    parts.join(".")
                }
                None => o.name.0.to_string(),
            },
        };
        let routine = self.session.procs.get(&name).ok_or_else(no_such)?;
        let (mode, params, columns) = {
            let r = routine.get();
            (r.mode(), r.sig.params.clone(), r.sig.columns.clone())
        };
        if mode == crate::proc::Mode::ReadWrite && self.reads_only {
            return Err(Error::new(
                codes::C42N02,
                format!(
                    "writing in read access mode: the procedure {name} may modify data and is called in a query"
                ),
            ));
        }
        if n.args.len() > params.len() {
            return Err(Error::new(
                codes::C22N11,
                format!(
                    "invalid argument: the procedure {name} takes at most {} arguments",
                    params.len()
                ),
            ));
        }
        let mut args = Vec::with_capacity(params.len());
        for (a, p) in n.args.iter().zip(&params) {
            let x = self.bind_value(a)?;
            args.push(self.at(a.1, |b| b.argument(&name, p, x))?);
        }
        for p in &params[n.args.len()..] {
            match &p.default {
                Some(v) => args.push(Expr::Lit(v.clone())),
                None => {
                    return Err(Error::new(
                        codes::C22N11,
                        format!(
                            "invalid argument: the procedure {name} needs its argument {}",
                            p.name
                        ),
                    ));
                }
            }
        }
        if in_query && n.yield_clause.is_none() && !columns.is_empty() {
            // Neo4j: "YIELD is necessary if the procedure call is part of
            // a larger Cypher statement" (Operations Manual, "Call
            // procedures"); `ResolvedCall.resultCheck` raises 42001 with
            // the cause 42N25 "missing YIELD", and lets a procedure without
            // result columns omit it. lpg's 42001 is reserved for text
            // `GQL.g4` rejects and for unsupported features, so the top
            // code is ISO 42002: the result columns cannot be referenced.
            return Err(Error::new(
                codes::C42002,
                format!(
                    "invalid reference: the result columns of the procedure {name} need YIELD inside a query"
                ),
            )
            .caused_by(Error::new(
                codes::C42N25,
                format!(
                    "missing YIELD: a procedure call inside a query does not name its results implicitly; use YIELD with the columns {}",
                    columns.join(", ")
                ),
            )));
        }
        let wanted: Vec<(usize, Box<str>)> = match &n.yield_clause {
            None => columns
                .iter()
                .enumerate()
                .map(|(i, c)| (i, c.as_str().into()))
                .collect(),
            Some(Spanned(items, _)) => {
                let mut out = Vec::new();
                for Spanned(item, span) in items {
                    let col = columns
                        .iter()
                        .position(|c| **c == *item.name.0)
                        .ok_or_else(|| {
                            self.locate(
                                Error::new(
                                    codes::C42002,
                                    format!("invalid reference: the procedure {name} has no result column {}", item.name.0),
                                ),
                                *span,
                            )
                        })?;
                    let var = item.alias.as_ref().map_or(&item.name.0, |a| &a.0);
                    out.push((col, var.clone()));
                }
                out
            }
        };
        let mut yields = Vec::new();
        let first = self.scope.len();
        for (col, var) in wanted {
            if self.taken(&var) {
                return Err(rule(&format!("the variable '{var}' is already bound")));
            }
            let slot = self.slot(&var, VarKind::Value, Ty::Any, None);
            self.scope.push((var, slot));
            yields.push((col, slot));
        }
        let graph = self.graph_index(self.current_graph);
        match mode {
            crate::proc::Mode::ReadOnly => self.reads = true,
            crate::proc::Mode::ReadWrite => self.writes = true,
        }
        let nulls = yields.iter().map(|(_, s)| *s).collect();
        let call = Part::Call {
            routine,
            args,
            yields,
            graph,
        };
        self.parts.push(if c.optional {
            Part::Nested {
                optional: true,
                parts: vec![call],
                nulls,
            }
        } else {
            call
        });
        Ok(self.scope[first..].to_vec())
    }

    pub(super) fn bind_match(
        &mut self,
        m: &ast::MatchStatement,
        optional: bool,
    ) -> Result<(), Error> {
        match m {
            ast::MatchStatement::Simple(t) => self.at(t.1, |b| b.match_table(&t.0, optional)),
            ast::MatchStatement::Optional(Spanned(op, span)) => match op {
                ast::OptionalOperand::Match(t) => self.at(t.1, |b| b.match_table(&t.0, true)),
                ast::OptionalOperand::Block(stmts) => {
                    if let [Spanned(inner, s)] = stmts.as_slice() {
                        return self.at(*s, |b| b.bind_match(inner, true));
                    }
                    self.at(*span, |b| b.bind_optional_block(stmts))
                }
            },
        }
    }

    fn match_table(
        &mut self,
        t: &ast::GraphPatternBindingTable,
        optional: bool,
    ) -> Result<(), Error> {
        let graph = self.graph_index(self.current_graph);
        let (before, first, parts) = (self.scope.len(), self.next, self.parts.len());
        let (pattern, read) =
            self.watching(|b| b.at(t.pattern.1, |b| b.bind_graph_pattern(&t.pattern.0, graph)))?;
        self.reads = true;
        let temporary = &t.pattern.0.temporary;
        let mut new = self.scope.split_off(before);
        new.retain(|(n, _)| !temporary.contains(n));
        if let Some(Spanned(names, span)) = &t.yield_clause {
            new = self.at(*span, |b| b.pattern_yield(names, &new, &read))?;
        }
        // The slots of the joins with values (`Binder::join_values`) are in
        // the incoming row too.
        let joined: Vec<Slot> = (self.parts[parts..].iter())
            .filter_map(|p| match p {
                Part::Project(p) => Some(p.output.as_slice()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect();
        let copy = optional
            .then(|| self.own_slots(&mut new, |s| s < first || joined.contains(&s)))
            .flatten();
        let found = Part::Match {
            optional: optional && copy.is_none(),
            graph,
            pattern,
        };
        self.parts.push(match copy {
            None => found,
            Some(copy) => Part::Nested {
                optional: true,
                parts: vec![found, copy],
                nulls: new.iter().map(|(_, s)| *s).collect(),
            },
        });
        self.scope.append(&mut new);
        Ok(())
    }

    fn bind_modifying(&mut self, m: &ast::DataModifyingStatement) -> Result<(), Error> {
        gate("GD01")?;
        let graph = self.graph_index(self.current_graph);
        self.writes = true;
        match m {
            ast::DataModifyingStatement::Insert(patterns) => {
                let pattern = self.bind_insert(patterns, graph)?;
                self.parts.push(Part::Insert { graph, pattern });
            }
            ast::DataModifyingStatement::Set(items) => {
                let mut out = Vec::new();
                for Spanned(item, span) in items {
                    out.push(self.at(*span, |b| b.bind_set_item(item))?);
                }
                // As an SQL `UPDATE`, every item of every row reads the
                // graph as it was before the `SET` (TS-20 "Values of a
                // `SET`"; rmp #497).
                self.before_writing(out.iter_mut().flat_map(SetItem::values_mut));
                self.parts.push(Part::Set { graph, items: out });
            }
            ast::DataModifyingStatement::Remove(items) => {
                let mut out = Vec::new();
                for Spanned(item, span) in items {
                    out.push(self.at(*span, |b| match item {
                        ast::RemoveItem::Property { variable, property } => {
                            let s = b.element(&variable.0)?;
                            Ok(RemoveItem::Prop(s, b.prop_key(&property.0)))
                        }
                        ast::RemoveItem::Label { variable, label } => {
                            let (s, l) = b.label_item(&variable.0, &label.0)?;
                            Ok(RemoveItem::Label(s, l))
                        }
                    })?);
                }
                self.parts.push(Part::Remove { graph, items: out });
            }
            ast::DataModifyingStatement::Delete { detach, items } => {
                // GD04 covers a delete item that is a simple expression,
                // GD03 one that is a subquery (ISO features insert;
                // gql-compat `optional/gd03/delete-item-is-a-subquery`).
                // A GD03 item is a value query expression (GQ18): its value
                // is the subquery's one row, evaluated per row like any other
                // delete item (rmp #198).
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    let sub = matches!(item.0, ast::Expr::ValueQuery(_));
                    gate(if sub { "GD03" } else { "GD04" })?;
                    let x = self.bind_value(item)?;
                    // A constant, an arithmetic result or a predicate is
                    // never a node, an edge or a path: 22G03 when the
                    // statement is compiled, as for any row (openCypher TCK
                    // @ `677cbaf` `Delete5.feature` [9] and
                    // `Delete1.feature` [8] expect it before any row).
                    let what = match &x {
                        Expr::Lit(
                            crate::types::Value::Null
                            | crate::types::Value::Node(_)
                            | crate::types::Value::Edge(_)
                            | crate::types::Value::Path(_),
                        ) => None,
                        Expr::Lit(v) => Some(crate::query::expr::type_name(v)),
                        Expr::Arith(..) | Expr::Neg(_) | Expr::Pos(_) => Some("a numeric value"),
                        Expr::Labels(..)
                        | Expr::Not(_)
                        | Expr::And(..)
                        | Expr::Or(..)
                        | Expr::Xor(..)
                        | Expr::IsTruth(..)
                        | Expr::IsNull(..)
                        | Expr::IsNormalized(..)
                        | Expr::IsTyped(..)
                        | Expr::Cmp(..)
                        | Expr::Exists(_) => Some("a truth value"),
                        _ => None,
                    };
                    if let Some(what) = what {
                        let e = crate::query::expr::invalid_type(&format!(
                            "DELETE needs a node, an edge or a path, not {what}"
                        ));
                        return Err(self.locate(e, item.1));
                    }
                    out.push(x);
                }
                // An item other than a variable may read an element that an
                // earlier row deletes.
                self.before_writing(&mut out);
                // NODETACH is the default (ISO 13.5; Neo4j: "functionally
                // the same as using simple DELETE").
                self.parts.push(Part::Delete {
                    graph,
                    detach: detach.unwrap_or(false),
                    items: out,
                });
            }
        }
        Ok(())
    }

    /// Computes `values` for every row before the statement being bound
    /// writes, in one projection, and leaves in their place the slots that
    /// hold them. A write operator reads all its input first, so no value
    /// sees what the statement wrote, in its own row or in another one (rmp
    /// #486, #497). A variable, a literal and a parameter need no
    /// projection. DuckDB binds the expressions of an `UPDATE` to one
    /// projection in the same way (@ `767d6279`
    /// `src/planner/binder/statement/bind_update.cpp:88-104`).
    pub(super) fn before_writing<'e>(&mut self, values: impl IntoIterator<Item = &'e mut Expr>) {
        let mut items = Vec::new();
        for e in values {
            if !matches!(e, Expr::Slot(_) | Expr::Lit(_) | Expr::Param(_)) {
                let slot = self.hidden(VarKind::Value, None);
                items.push((slot, std::mem::replace(e, Expr::Slot(slot))));
            }
        }
        if items.is_empty() {
            return;
        }
        let output = items.iter().map(|(s, _)| *s).collect();
        self.parts.push(Part::Project(Project {
            items,
            aggregates: Vec::new(),
            post: Vec::new(),
            distinct: false,
            having: None,
            output,
        }));
    }

    /// The slot of the visible variable `name`, whose element a `SET` or a
    /// `REMOVE` item changes or an `INSERT` joins: a variable of a pattern, or one that may hold a
    /// node or an edge as a value, which the row decides (rmp #621). A
    /// definition is copied to a slot of the row.
    pub(super) fn element(&mut self, name: &str) -> Result<Slot, Error> {
        let (slot, defined) = match (self.lookup(name), self.constant(name)) {
            (Some(s), _) => (s, false),
            (None, Some(s)) => (s, true),
            (None, None) => return Err(undefined(name)),
        };
        if self.slots[slot].kind == VarKind::Value && self.plain.contains(&slot) {
            return Err(rule(&format!("'{name}' is not a node or edge variable")));
        }
        if !defined {
            return Ok(slot);
        }
        let mut value = Expr::Const(slot);
        self.before_writing([&mut value]);
        match value {
            Expr::Slot(s) => Ok(s),
            _ => Err(undefined(name)),
        }
    }

    fn bind_set_item(&mut self, item: &ast::SetItem) -> Result<SetItem, Error> {
        match item {
            ast::SetItem::Property {
                variable,
                property,
                value,
            } => {
                let s = self.element(&variable.0)?;
                let key = self.prop_key(&property.0);
                let v = self.bind_value(value)?;
                Ok(SetItem::Prop(s, key, v))
            }
            ast::SetItem::AllProperties {
                variable,
                properties,
            } => {
                let s = self.element(&variable.0)?;
                Ok(SetItem::All(s, self.insert_props(Some(properties))?))
            }
            ast::SetItem::Label { variable, label } => {
                let (s, l) = self.label_item(&variable.0, &label.0)?;
                Ok(SetItem::Label(s, l))
            }
        }
    }

    /// The slot and label of a `SET` or `REMOVE` label item (GD02). Only a
    /// node has a label set: an edge has one edge type, fixed when it is
    /// inserted (TS-06), so a label item on an edge variable is an access
    /// rule violation (42000), as openCypher rejects `SET r:L` at compile
    /// time.
    fn label_item(&mut self, variable: &str, label: &str) -> Result<(Slot, Name), Error> {
        gate("GD02")?;
        let s = self.element(variable)?;
        if self.slots[s].kind == VarKind::Edge {
            return Err(rule(&format!(
                "'{variable}' is an edge variable: an edge has no label set to change"
            )));
        }
        Ok((s, self.label(label, false)))
    }

    // ---------------------------------------------------------------
    // Results and projections.

    fn bind_result(&mut self, r: &ast::ResultStatement) -> Result<(), Error> {
        match r {
            ast::ResultStatement::Finish => {
                self.columns.clear();
                self.scope.clear();
                Ok(())
            }
            ast::ResultStatement::Return {
                statement,
                order_by,
            } => {
                let keys = order_by.as_ref().map_or(&[][..], |o| &o.0.order_by);
                self.at(statement.1, |b| b.bind_return(&statement.0, keys))?;
                if let Some(o) = order_by {
                    self.page(o.0.offset.as_ref(), o.0.limit.as_ref())?;
                }
                Ok(())
            }
        }
    }

    fn bind_select(&mut self, sel: &ast::SelectStatement) -> Result<(), Error> {
        let distinct = matches!(
            sel.quantifier,
            Some(Spanned(ast::SetQuantifier::Distinct, _))
        );
        let mut clauses = Clauses {
            distinct,
            ..Clauses::default()
        };
        if let Some(body) = &sel.body {
            match &body.from.0 {
                ast::SelectFrom::GraphMatches(list) => {
                    let graph = self.current_graph;
                    for Spanned(gm, span) in list {
                        self.at(*span, |b| {
                            // As the parts of a query with `USE`.
                            b.current_graph = graph;
                            b.current_graph = b.resolve_graph_expr(&gm.graph.0)?;
                            b.bind_match(&gm.statement.0, false)
                        })?;
                    }
                }
                ast::SelectFrom::Query { graph, query } => {
                    if let Some(g) = graph {
                        self.at(g.1, |b| {
                            b.current_graph = b.resolve_graph_expr(&g.0)?;
                            Ok(())
                        })?;
                    }
                    self.at(query.1, |b| {
                        b.bind_query_body(&query.0, "a SELECT statement")
                    })?;
                }
            }
            if let Some(w) = &body.where_clause {
                let e = self.at(w.1, |b| b.bind_condition(w))?;
                self.parts.push(Part::Filter(e));
            }
            clauses.group_by = body.group_by.as_ref();
            clauses.having = body.having.as_ref();
            clauses.order_by = body.order_by.as_deref().unwrap_or(&[]);
        }
        self.bind_projection(&sel.items, &clauses)?;
        if let Some(body) = &sel.body {
            self.page(body.offset.as_ref(), body.limit.as_ref())?;
        }
        Ok(())
    }
}

/// Whether every statement of `list` is a `CALL`.
pub(super) fn only_calls(list: &[Spanned<ast::CatalogModifyingStatement>]) -> bool {
    list.iter()
        .all(|c| matches!(c.0, ast::CatalogModifyingStatement::Call(_)))
}

/// Whether a statement of `list` is a `CALL`.
pub(super) fn has_call(list: &[Spanned<ast::CatalogModifyingStatement>]) -> bool {
    list.iter()
        .any(|c| matches!(c.0, ast::CatalogModifyingStatement::Call(_)))
}

/// Whether `st` is a catalog-modifying statement that is not only calls.
fn modifies_catalog(Spanned(st, _): &Spanned<ast::Statement>) -> bool {
    matches!(st, ast::Statement::Catalog(list) if !only_calls(list))
}

/// The 42002 "invalid reference" error of an undefined variable, with
/// Neo4j's cause 42N62.
pub(super) fn undefined(name: &str) -> Error {
    Error::new(
        codes::C42002,
        format!("invalid reference: the variable '{name}' is not defined"),
    )
    .caused_by(Error::new(
        codes::C42N62,
        format!("the variable '{name}' is not defined"),
    ))
}

/// `e` with every slot reference replaced by `f(slot)`.
pub(super) fn map_slots(e: Expr, f: &mut dyn FnMut(Slot) -> Expr) -> Expr {
    replace(e, &mut |x| match x {
        Expr::Slot(s) => Some(f(*s)),
        _ => None,
    })
}

/// `e` with every sub-expression for which `f` gives another one replaced
/// by it, from the outermost ones in; `e` itself is the first.
pub(super) fn replace(e: Expr, f: &mut dyn FnMut(&Expr) -> Option<Expr>) -> Expr {
    if let Some(x) = f(&e) {
        return x;
    }
    let b = |x: Box<Expr>, f: &mut dyn FnMut(&Expr) -> Option<Expr>| Box::new(replace(*x, f));
    match e {
        Expr::Prop(x, k) => Expr::Prop(b(x, f), k),
        Expr::Labels(x, t) => Expr::Labels(b(x, f), t),
        Expr::Not(x) => Expr::Not(b(x, f)),
        Expr::And(x, y) => {
            let x = b(x, f);
            Expr::And(x, b(y, f))
        }
        Expr::Or(x, y) => {
            let x = b(x, f);
            Expr::Or(x, b(y, f))
        }
        Expr::Xor(x, y) => {
            let x = b(x, f);
            Expr::Xor(x, b(y, f))
        }
        Expr::Graph(op, xs) => Expr::Graph(op, xs.into_iter().map(|x| replace(x, f)).collect()),
        Expr::IsTruth(x, n, t) => Expr::IsTruth(b(x, f), n, t),
        Expr::IsNull(x, n) => Expr::IsNull(b(x, f), n),
        Expr::IsNormalized(x, n, form) => Expr::IsNormalized(b(x, f), n, form),
        Expr::IsTyped(x, n, t) => Expr::IsTyped(b(x, f), n, t),
        Expr::Convert(x, how, t) => Expr::Convert(b(x, f), how, t),
        Expr::Cmp(o, x, y) => {
            let x = b(x, f);
            Expr::Cmp(o, x, b(y, f))
        }
        Expr::Arith(o, x, y) => {
            let x = b(x, f);
            Expr::Arith(o, x, b(y, f))
        }
        Expr::Neg(x) => Expr::Neg(b(x, f)),
        Expr::Pos(x) => Expr::Pos(b(x, f)),
        Expr::Concat(x, y) => {
            let x = b(x, f);
            Expr::Concat(x, b(y, f))
        }
        Expr::Call(func, xs) => Expr::Call(func, xs.into_iter().map(|x| replace(x, f)).collect()),
        Expr::Coalesce(xs) => Expr::Coalesce(xs.into_iter().map(|x| replace(x, f)).collect()),
        Expr::Case(ws, e) => {
            let ws = ws
                .into_iter()
                .map(|(c, r)| {
                    let c = replace(c, f);
                    (c, replace(r, f))
                })
                .collect();
            Expr::Case(ws, b(e, f))
        }
        Expr::NullIf(x, y) => {
            let x = b(x, f);
            Expr::NullIf(x, b(y, f))
        }
        Expr::Switch(x, ws, e) => {
            let x = b(x, f);
            let ws = ws
                .into_iter()
                .map(|(tests, r)| {
                    let tests = tests
                        .into_iter()
                        .map(|t| t.map(|x| replace(x, f)))
                        .collect();
                    (tests, replace(r, f))
                })
                .collect();
            Expr::Switch(x, ws, b(e, f))
        }
        Expr::Record(fs) => Expr::Record(fs.into_iter().map(|(n, x)| (n, replace(x, f))).collect()),
        Expr::Let(defs, x) => {
            let defs = defs.into_iter().map(|(s, d)| (s, replace(d, f))).collect();
            Expr::Let(defs, b(x, f))
        }
        Expr::Each(defs, fold, x) => {
            let defs = defs.into_iter().map(|(s, d)| (s, replace(d, f))).collect();
            Expr::Each(defs, fold, b(x, f))
        }
        e @ (Expr::Lit(_)
        | Expr::Slot(_)
        | Expr::Param(_)
        | Expr::Const(_)
        | Expr::Exists(_)
        | Expr::ValueQuery(..)
        | Expr::TableQuery(..)
        | Expr::SessionUser) => e,
    }
}
