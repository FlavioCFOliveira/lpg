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
use crate::catalog::Kind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::ast;
use crate::query::bound::Part;
use crate::query::expr::typed::Conversion;
use crate::query::expr::{Expr, Slot, invalid_type, type_name};
use crate::query::features::gate;
use crate::query::functions::Func;
use crate::sync::Arc;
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
        self.references = true;
        let x = match g {
            ast::GraphExpr::Object(o) => self.object_value(o)?,
            ast::GraphExpr::Name(n) if self.names_value(n) => self.variable(n)?,
            _ => return Ok(Expr::Lit(Value::Graph(self.resolve_graph_expr(g)?))),
        };
        Ok(match x {
            Expr::Lit(Value::Graph(_)) => x,
            x => Expr::Call(Func::GraphRef, vec![x]).fold(),
        })
    }

    /// `[BINDING] TABLE <binding table expression>` as a value.
    pub(super) fn table_value(&mut self, t: &ast::BindingTableExpr) -> Result<Expr, Error> {
        gate("GE02")?;
        self.references = true;
        let x = match t {
            ast::BindingTableExpr::Nested(p) => {
                return self.at(p.1, |b| b.table_query(&p.0));
            }
            ast::BindingTableExpr::Object(o) => self.object_value(o)?,
            ast::BindingTableExpr::Name(n) => self.variable(n)?,
            // The catalog of a database holds no binding tables.
            ast::BindingTableExpr::Reference(r) => {
                let name = match r {
                    ast::BindingTableRef::Object(o) => &*o.name.0,
                    ast::BindingTableRef::Delimited(n) | ast::BindingTableRef::Parameter(n) => n,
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

    /// The value of the visible variable `name`.
    pub(super) fn variable(&self, name: &str) -> Result<Expr, Error> {
        match self.lookup(name) {
            Some(s) => Ok(Expr::Slot(s)),
            None => Err(undefined(name)),
        }
    }

    /// Whether `name`, where a graph's name or a variable is expected, is a
    /// visible variable that can hold a graph: it then hides the graph of
    /// that name in the catalog.
    pub(super) fn names_value(&self, name: &str) -> bool {
        self.lookup(name)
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
        match self.tx.object(id)? {
            Some(o) if o.kind == Kind::Graph => Ok(id),
            _ => Err(Error::new(
                codes::C22G11,
                "reference value, referent deleted: the graph was dropped",
            )),
        }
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
            Expr::Slot(s) => Ok(self.known_graphs.get(s).copied()),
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

    /// Notes that `slot` has the graph of `x` in every row, if it is so.
    pub(super) fn note_graph(&mut self, slot: Slot, x: &Expr) {
        if self.is_graph(x)
            && let Ok(Some(id)) = self.graph_of(x)
        {
            self.known_graphs.insert(slot, id);
        }
    }

    /// Whether `x` is one graph for every row, by its form.
    fn is_graph(&self, x: &Expr) -> bool {
        match x {
            Expr::Lit(v) => matches!(v, Value::Graph(_)),
            Expr::Slot(s) => self.known_graphs.contains_key(s),
            Expr::Param(i) => {
                matches!(self.given.get(&*self.params[*i]), Some(Value::Graph(_)))
            }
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
        let Some(v) = self.given.get(name) else {
            return Err(crate::query::exec::not_given(name));
        };
        let v = v.clone();
        let i = self.param(name);
        if !self.fixed.contains(&i) {
            self.fixed.push(i);
        }
        Ok(v)
    }
}
