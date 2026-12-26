//! Graph and binding table expressions (GE01, GE02, rmp #581).
//!
//! **Which graph a clause works in.** A plan is made for the graphs it reads,
//! so a graph expression after `USE`, or in another clause that names a
//! graph, must be known when the statement is bound: a name, a parameter, a
//! variable defined as one of them, or a value query that only gives one. An
//! expression that needs a row fails with 42001. As a value, a graph
//! expression can depend on a row.

use super::Binder;
use super::statements::{rule, undefined};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::proc::{Kind as ParameterKind, Parameter};
use crate::query::ast;
use crate::query::bound::{Part, VarKind, late_index};
use crate::query::expr::graph::GraphOp;
use crate::query::expr::typed::Conversion;
use crate::query::expr::{Expr, Slot, invalid_type, type_name};
use crate::query::features::gate;
use crate::query::functions::Func;
use crate::sync::Arc;
use crate::tx::status::Status;
use crate::types::Value;

/// The error of a graph expression that must name one graph when the
/// statement is bound, and does not.
fn not_static() -> Error {
    Error::new(
        codes::C42001,
        "invalid syntax: the graph a clause works in must be known before the statement runs: \
         a name, a parameter, or a variable defined as one of them, not a value that depends on \
         a row",
    )
}

impl Binder<'_> {
    /// `[PROPERTY] GRAPH <graph expression>` as a value.
    pub(super) fn graph_value(&mut self, g: &ast::GraphExpr) -> Result<Expr, Error> {
        gate("GE01")?;
        let x = match g {
            ast::GraphExpr::Object(o) => self.object_value(o)?,
            ast::GraphExpr::Name(n) if self.names_value(n) => self.variable(n)?,
            _ => {
                let id = self.resolve_graph_expr(g)?;
                return Ok(match late_index(id) {
                    Some(i) => Expr::Graph(GraphOp::Named(self.late[i].clone()), Vec::new()),
                    None => Expr::Lit(Value::Graph(id)),
                });
            }
        };
        Ok(match x {
            Expr::Lit(Value::Graph(_)) => x,
            x => Expr::Call(Func::GraphRef, vec![x]).fold(),
        })
    }

    /// `[BINDING] TABLE <binding table expression>` as a value.
    pub(super) fn table_value(&mut self, t: &ast::BindingTableExpr) -> Result<Expr, Error> {
        gate("GE02")?;
        let x = match t {
            ast::BindingTableExpr::Nested(p) => {
                return self.at(p.1, |b| b.table_query(&p.0));
            }
            ast::BindingTableExpr::Object(o) => self.object_value(o)?,
            ast::BindingTableExpr::Name(n) => self.variable(n)?,
            // The catalog of a database holds no binding tables.
            ast::BindingTableExpr::Reference(r) => {
                let name = match r {
                    ast::BindingTableRef::Object(o) => o.name.0.clone(),
                    ast::BindingTableRef::Delimited(n) => n.clone(),
                    ast::BindingTableRef::Parameter(p) => {
                        self.named_object(p, "binding table")?.name.0
                    }
                };
                return Err(Error::new(
                    codes::C42002,
                    format!("invalid reference: no binding table '{name}' in the catalog"),
                ));
            }
        };
        Ok(Expr::Call(Func::TableRef, vec![x]).fold())
    }

    /// `{ … }` as a binding table: its result columns and rows.
    fn table_query(&mut self, p: &ast::Procedure) -> Result<Expr, Error> {
        let (i, result) = self.subquery(|b| b.bind_query_body(p, "a binding table expression"))?;
        if result.is_empty() {
            return Err(rule("a binding table expression without a column"));
        }
        let columns: Vec<(Arc<str>, Slot)> = result
            .into_iter()
            .map(|(n, s)| (Arc::from(&*n), s))
            .collect();
        Ok(Expr::TableQuery(i, columns.into()))
    }

    fn object_value(&mut self, o: &ast::ObjectExpr) -> Result<Expr, Error> {
        match o {
            ast::ObjectExpr::Variable(e)
            | ast::ObjectExpr::Parenthesized(e)
            | ast::ObjectExpr::Primary(e) => self.bind_value(e),
        }
    }

    /// The value of the visible variable `name`; in the argument of an
    /// aggregate, an element of a group variable.
    pub(super) fn variable(&mut self, name: &str) -> Result<Expr, Error> {
        match self.lookup(name) {
            Some(s) => Ok(Expr::Slot(self.element_of(s).unwrap_or(s))),
            None => match self.constant(name) {
                Some(s) => Ok(Expr::Const(s)),
                None => Err(undefined(name)),
            },
        }
    }

    /// Whether `name`, where a graph's name or a variable is expected, is a
    /// visible variable that can hold a graph: it then hides the graph of
    /// that name in the catalog.
    pub(super) fn names_value(&self, name: &str) -> bool {
        self.lookup(name)
            .or_else(|| self.constant(name))
            .is_some_and(|s| self.slots[s].ty == crate::query::bound::Ty::Any)
    }

    /// The graph of the graph expression `x`, bound where a clause needs it
    /// before a row is read.
    ///
    /// # Errors
    ///
    /// 42001 for an expression that depends on a row; 22G03 for a parameter
    /// of another type; 42002 for one that is not given; 22G11 for a graph
    /// that was dropped.
    pub(super) fn static_graph(&mut self, x: &Expr) -> Result<u64, Error> {
        let id = match self.graph_of(x)? {
            Some(id) => id,
            None => return Err(not_static()),
        };
        if late_index(id).is_none() {
            crate::query::exec::stored_graph(self.tx, id)?;
        }
        Ok(id)
    }

    /// The graph `x` is for every row; `None` if that depends on one.
    fn graph_of(&mut self, x: &Expr) -> Result<Option<u64>, Error> {
        let not_a_graph = |v: &Value| {
            Err(invalid_type(&format!(
                "a graph expression of {}",
                type_name(v)
            )))
        };
        match x {
            Expr::Lit(Value::Graph(id)) => Ok(Some(*id)),
            Expr::Graph(GraphOp::Named(path), _) => Ok(Some(self.late_graph(path))),
            Expr::Lit(v) => not_a_graph(v),
            Expr::Call(Func::GraphRef, args) => match args.as_slice() {
                [x] => self.graph_of(x),
                _ => Ok(None),
            },
            Expr::Param(i) => {
                let name = self.params[*i].clone();
                match self.fixed_param(&name)? {
                    Value::Graph(id) => Ok(Some(id)),
                    v => not_a_graph(&v),
                }
            }
            Expr::Slot(s) | Expr::Const(s) => Ok(self.known_graphs.get(s).copied()),
            Expr::Convert(x, Conversion::Assign, _) => self.graph_of(x),
            Expr::ValueQuery(i, s) => match self.subqueries[*i].as_slice() {
                [Part::Project(p)]
                    if p.aggregates.is_empty() && p.post.is_empty() && p.having.is_none() =>
                {
                    match p.items.iter().find(|(t, _)| t == s) {
                        Some((_, x)) => {
                            let x = x.clone();
                            self.graph_of(&x)
                        }
                        None => Ok(None),
                    }
                }
                _ => Ok(None),
            },
            _ => Ok(None),
        }
    }

    /// Notes what is known of `slot`, whose value is `x`: that it has the same
    /// graph in every row, or an element in none.
    pub(super) fn note(&mut self, slot: Slot, x: &Expr) {
        if self.is_plain(x) {
            self.plain.insert(slot);
        }
        if self.is_graph(x)
            && let Ok(Some(id)) = self.graph_of(x)
        {
            self.known_graphs.insert(slot, id);
        }
    }

    /// Whether `x` is a node or an edge in no row, by its form.
    fn is_plain(&self, x: &Expr) -> bool {
        match x {
            Expr::Lit(v) => !matches!(v, Value::Null | Value::Node(_) | Value::Edge(_)),
            Expr::Slot(s) | Expr::Const(s) => self.plain.contains(s),
            // No property holds an element, unlike the field of a record.
            Expr::Prop(x, _) => matches!(
                **x,
                Expr::Slot(s) if matches!(self.slots[s].kind, VarKind::Node | VarKind::Edge)
            ),
            // No function and no operator returns an element.
            Expr::Call(..)
            | Expr::Not(_)
            | Expr::And(..)
            | Expr::Or(..)
            | Expr::Xor(..)
            | Expr::Labels(..)
            | Expr::IsTruth(..)
            | Expr::IsNull(..)
            | Expr::IsNormalized(..)
            | Expr::IsTyped(..)
            | Expr::Cmp(..)
            | Expr::Arith(..)
            | Expr::Neg(_)
            | Expr::Pos(_)
            | Expr::Concat(..) => true,
            _ => false,
        }
    }

    /// Whether no element of the list `x` is a node or an edge, by its form.
    pub(super) fn holds_plain(&self, x: &Expr) -> bool {
        match x {
            Expr::Lit(Value::List(l)) => l
                .iter()
                .all(|v| !matches!(v, Value::Null | Value::Node(_) | Value::Edge(_))),
            Expr::Call(Func::List, xs) => xs.iter().all(|x| self.is_plain(x)),
            _ => false,
        }
    }

    /// Whether `x` is one graph for every row, by its form.
    fn is_graph(&self, x: &Expr) -> bool {
        match x {
            Expr::Lit(v) => matches!(v, Value::Graph(_)),
            Expr::Graph(op, _) => matches!(op, GraphOp::Named(_)),
            Expr::Slot(s) | Expr::Const(s) => self.known_graphs.contains_key(s),
            Expr::Param(i) => {
                matches!(self.given(&self.params[*i]), Some(Value::Graph(_)))
            }
            Expr::ValueQuery(i, s) => match self.subqueries[*i].as_slice() {
                [Part::Project(p)] => p.items.iter().any(|(t, x)| t == s && self.is_graph(x)),
                _ => false,
            },
            Expr::Convert(x, Conversion::Assign, _) => self.is_graph(x),
            Expr::Call(Func::GraphRef, args) => args.iter().all(|x| self.is_graph(x)),
            _ => false,
        }
    }

    /// The value of parameter `name`, which the bound form then depends on:
    /// a cached plan serves only the requests that give the same one.
    ///
    /// # Errors
    ///
    /// 42002 for a parameter that is not given.
    pub(super) fn fixed_param(&mut self, name: &str) -> Result<Value, Error> {
        if let Some((_, e)) = self.session_value(name) {
            return match e {
                Expr::Lit(v) => Ok(v.clone()),
                _ => Err(Error::new(
                    codes::C42001,
                    format!(
                        "invalid syntax: ${name} names an object, and this request sets it to a \
                         value that is only known when it runs"
                    ),
                )),
            };
        }
        let Some(v) = self.given(name) else {
            return Err(crate::query::exec::not_given(name));
        };
        let v = v.clone();
        let i = self.param(name);
        if !self.fixed.contains(&i) {
            self.fixed.push(i);
        }
        Ok(v)
    }

    /// The value of parameter `name`: the request's, else the session's.
    pub(super) fn given(&self, name: &str) -> Option<&Value> {
        self.given
            .get(name)
            .or_else(|| self.session.params.get(name))
    }

    /// The text of the reference parameter `$$name` (GE08), read with
    /// `parse` as a reference to a `what`, as if it stood in the statement.
    ///
    /// # Errors
    ///
    /// 22G03 for a value that is not such a text; as [`Binder::fixed_param`].
    fn named<T>(
        &mut self,
        name: &str,
        what: &str,
        parse: impl FnOnce(&str, Option<&Status>) -> Result<(T, crate::query::parser::Invalids), Error>,
    ) -> Result<T, Error> {
        gate("GE08")?;
        let text = match self.fixed_param(name)? {
            Value::String(s) => s,
            v => {
                return Err(invalid_type(&format!(
                    "the reference parameter $${name} of {}",
                    type_name(&v)
                )));
            }
        };
        parse(&text, self.tx.status())
            .and_then(|(r, invalid)| super::check_text(&text, &invalid).map(|()| r))
            .map_err(|e| {
                if e.code() == "25N14" {
                    return e;
                }
                Error::new(
                    codes::C22G03,
                    format!(
                        "invalid value type: the text of the reference parameter $${name} names \
                         no {what}"
                    ),
                )
                .caused_by(e)
            })
    }

    /// The schema reference that `$$name` holds.
    pub(super) fn named_schema(&mut self, name: &str) -> Result<ast::SchemaRef, Error> {
        self.named(name, "schema", crate::query::parser::parse_schema_reference)
    }

    /// The reference that `$$name` holds, to an object of a schema: a `what`.
    pub(super) fn named_object(
        &mut self,
        name: &str,
        what: &str,
    ) -> Result<ast::CatalogObjectRef, Error> {
        self.named(name, what, crate::query::parser::parse_object_reference)
    }

    /// The graph that `$$name` holds as a value (GE04), if it holds one
    /// (gql-compat `optional/ge04/graph-parameter`).
    pub(super) fn given_graph(&mut self, name: &str) -> Result<Option<u64>, Error> {
        gate("GE08")?;
        match self.fixed_param(name)? {
            Value::Graph(id) => {
                gate("GE04")?;
                crate::query::exec::stored_graph(self.tx, id)?;
                Ok(Some(id))
            }
            _ => Ok(None),
        }
    }

    /// The graph reference that `$$name` holds as a text.
    pub(super) fn named_graph(&mut self, name: &str) -> Result<ast::GraphRef, Error> {
        self.named(name, "graph", crate::query::parser::parse_graph_reference)
    }

    /// The argument `x` of the procedure `name` for its parameter `p`
    /// (GP14, GP15): assigned to the type of a table's columns. The call
    /// checks what kind of value it is.
    pub(super) fn argument(&mut self, name: &str, p: &Parameter, x: Expr) -> Result<Expr, Error> {
        let columns = match &p.kind {
            ParameterKind::Value => return Ok(x),
            ParameterKind::Graph => {
                gate("GP15")?;
                return Ok(x);
            }
            ParameterKind::Table(columns) => {
                gate("GP14")?;
                columns
            }
        };
        if columns.is_empty() {
            return Ok(x);
        }
        let mut types = Vec::with_capacity(columns.len());
        for (column, text) in columns {
            let t = crate::query::parser::parse_value_type(text, None)
                .and_then(|(t, invalid)| {
                    super::check_text(text, &invalid)?;
                    self.value_type(&t.0)
                })
                .map_err(|e| {
                    Error::new(
                        codes::C22N11,
                        format!(
                            "invalid argument: the procedure {name} declares the column {column} \
                             of its parameter {} with a type that is not supported",
                            p.name
                        ),
                    )
                    .caused_by(e)
                })?;
            types.push((column.clone(), t));
        }
        let t = self.table_type(types, p.default.is_some())?;
        Ok(Expr::Convert(Box::new(x), Conversion::Assign, Arc::new(t)))
    }
}
