//! Binding of projections: `RETURN` and `SELECT` with their grouping,
//! `HAVING` and `ORDER BY` (rmp #43, #547).
//!
//! A sort key is any value expression (GQ14). It reads the result columns
//! and, unless the projection groups or is `DISTINCT`, the variables before
//! it (GQ16, GA07). After a grouping it reads the grouping keys and
//! aggregates, which the projection computes for it (GF20); after `DISTINCT`
//! only the result columns, or an expression one of them holds.
//
// The grouping of a projection, the scope of its sort keys and the
// aggregates hoisted out of them are ported from zu @ a821319
// crates/zu-query/src/binder.rs `bind_projection`,
// `lift_over_the_grouping`, `hoist_sort_aggregates` (Apache-2.0). Adapted:
// lpg's rows keep every slot, so that a sort key reads the variables before
// the projection in place; `GROUP BY` takes binding variables, as the ISO
// BNF has it, and its keys need not be returned.

use super::Binder;
use super::expr::ExprCtx;
use super::statements::{replace, rule, undefined};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::aggregate::AggKind;
use crate::query::ast;
use crate::query::bound::{Part, Project, Ty, VarKind};
use crate::query::expr::{Expr, Slot};
use crate::query::features::gate;
use crate::query::span::{Span, Spanned};
use crate::types::Value;

/// An aggregate: its slot, function, `DISTINCT` and argument.
type Agg = (Slot, AggKind, bool, Expr);

/// One projected item: its column name and its value.
struct Item<'x> {
    name: Box<str>,
    src: Src<'x>,
    /// Where the name is.
    at: Span,
}

/// The value of a projected item.
enum Src<'x> {
    /// An expression of the statement.
    Expr(&'x Spanned<ast::Expr>),
    /// A variable of `*`.
    Slot(Slot),
}

/// The clauses of a projection.
#[derive(Default)]
pub(super) struct Clauses<'x> {
    pub(super) distinct: bool,
    pub(super) group_by: Option<&'x Spanned<ast::GroupBy>>,
    pub(super) having: Option<&'x Spanned<ast::Expr>>,
    pub(super) order_by: &'x [Spanned<ast::SortSpec>],
}

/// A bound sort specification: its key, whether it is descending, and
/// whether it puts nulls first when that is written.
type SortKey = (Expr, bool, Option<bool>);

/// The keys that sort by `specs`. NULL is the greatest value (IS001), so a
/// null ordering that differs from that needs a key before the
/// specification's own: whether it is NULL.
fn sort_keys(specs: Vec<SortKey>) -> Vec<(Expr, bool)> {
    let mut out = Vec::with_capacity(specs.len());
    for (e, descending, first) in specs {
        if let Some(first) = first
            && first != descending
        {
            out.push((Expr::IsNull(Box::new(e.clone()), false), first));
        }
        out.push((e, descending));
    }
    out
}

/// What an expression above a grouping or a `DISTINCT` may read.
struct Above<'g> {
    /// Slots and the expressions they hold.
    held: &'g [(Slot, Expr)],
    /// The slots readable as they are.
    slots: Vec<Slot>,
    /// Slots below it hold the values of an enclosing statement, which are
    /// the same for every row.
    outer: Slot,
    /// Whether any expression in `held` is replaced by its slot, or only a
    /// plain variable.
    whole: bool,
}

impl Above<'_> {
    /// `e` over the slots it may read.
    fn rewrite(&self, e: Expr) -> Result<Expr, Error> {
        let mut bad = false;
        let own = e.lets();
        let out = replace(e, &mut |x| {
            let held = self.held.iter().find(|(_, k)| k == x);
            match (x, held) {
                (Expr::Slot(s), None) => {
                    bad |= *s >= self.outer && !self.slots.contains(s) && !own.contains(s);
                    None
                }
                (Expr::Slot(_), Some((o, _))) => Some(Expr::Slot(*o)),
                (_, Some((o, _))) if self.whole => Some(Expr::Slot(*o)),
                _ => None,
            }
        });
        if bad {
            return Err(rule(
                "a value read outside an aggregate must be a grouping key returned as a plain variable",
            ));
        }
        Ok(out)
    }
}

impl Binder<'_> {
    /// `RETURN`, with the `ORDER BY` that follows it.
    pub(super) fn bind_return(
        &mut self,
        r: &ast::ReturnStatement,
        order_by: &[Spanned<ast::SortSpec>],
    ) -> Result<(), Error> {
        let clauses = Clauses {
            distinct: matches!(r.quantifier, Some(Spanned(ast::SetQuantifier::Distinct, _))),
            group_by: r.group_by.as_ref(),
            having: None,
            order_by,
        };
        self.bind_projection(&r.items, &clauses)
    }

    /// The items of `RETURN` or `SELECT`; `*` gives every visible variable.
    fn items<'x>(&self, items: &'x Spanned<ast::ReturnItems>) -> Result<Vec<Item<'x>>, Error> {
        match &items.0 {
            // `*`: every visible variable, in the order they were declared.
            ast::ReturnItems::All => {
                let mut out: Vec<Item<'x>> = Vec::new();
                for (n, _) in &self.scope {
                    if !n.starts_with('$')
                        && !out.iter().any(|i| i.name == *n)
                        && let Some(s) = self.lookup(n)
                    {
                        out.push(Item {
                            name: n.clone(),
                            src: Src::Slot(s),
                            at: Span::default(),
                        });
                    }
                }
                if out.is_empty() {
                    return Err(self.locate(rule("RETURN * with no variable in scope"), items.1));
                }
                Ok(out)
            }
            ast::ReturnItems::NoBindings => Ok(Vec::new()),
            ast::ReturnItems::Items(list) => Ok(list
                .iter()
                .map(|Spanned(i, _)| {
                    let name: Box<str> = match (&i.alias, &i.value.0) {
                        (Some(Spanned(a, _)), _) => a.clone(),
                        (None, ast::Expr::Variable(v)) => v.clone(),
                        (None, _) => self.text_of(i.value.1).trim().into(),
                    };
                    Item {
                        name,
                        src: Src::Expr(&i.value),
                        at: i.alias.as_ref().map_or(i.value.1, |a| a.1),
                    }
                })
                .collect()),
        }
    }

    /// Binds a projection with its sort and makes its columns the scope.
    /// Without `GROUP BY`, the items without an aggregate are the grouping
    /// keys when an item, `HAVING` or a sort key holds one.
    pub(super) fn bind_projection(
        &mut self,
        items: &Spanned<ast::ReturnItems>,
        c: &Clauses<'_>,
    ) -> Result<(), Error> {
        let unit = matches!(items.0, ast::ReturnItems::NoBindings);
        let items = self.items(items)?;
        let mut aggs: Vec<Agg> = Vec::new();
        let mut bound: Vec<(Box<str>, Expr, bool)> = Vec::new();
        for it in items {
            if bound.iter().any(|(n, _, _)| *n == it.name) {
                let what = format!("the column name '{}' is used twice", it.name);
                let e = rule(&what).caused_by(Error::new(codes::C42N38, what));
                return Err(self.locate(e, it.at));
            }
            match it.src {
                Src::Slot(s) => bound.push((it.name, Expr::Slot(s), false)),
                Src::Expr(x) => {
                    let mut ctx = ExprCtx::aggregating(&mut aggs);
                    let e = self.at(x.1, |b| b.bind_expr(&x.0, &mut ctx))?;
                    let saw = ctx.saw_aggregate;
                    bound.push((it.name, e, saw));
                }
            }
        }
        let having = match c.having {
            None => None,
            Some(h) => {
                let mut ctx = ExprCtx::aggregating(&mut aggs);
                Some(self.at(h.1, |b| {
                    let e = b.bind_expr(&h.0, &mut ctx)?;
                    b.boolean(&e, "HAVING")?;
                    Ok(e)
                })?)
            }
        };
        let mut scope = Vec::with_capacity(bound.len());
        let mut plain = Vec::new();
        let mut post = Vec::new();
        for (name, e, saw) in bound {
            let (kind, ty, graph) = match &e {
                Expr::Slot(s) => (self.slots[*s].kind, self.slots[*s].ty, self.slots[*s].graph),
                _ => (VarKind::Value, Ty::Any, None),
            };
            let out = self.slot(&name, kind, ty, graph);
            scope.push((name, out));
            if saw {
                post.push((out, e));
            } else {
                plain.push((out, e));
            }
        }
        let output: Vec<Slot> = scope.iter().map(|(_, s)| *s).collect();
        let mut keys = match c.group_by {
            None => None,
            Some(g) => Some(self.at(g.1, |b| b.group_keys(&g.0, &scope, &mut plain, &post))?),
        };
        let mut order = self.projected_sort_keys(c.order_by, &scope, &mut aggs)?;
        let grouped = keys.is_some() || !aggs.is_empty() || having.is_some();
        let project = if grouped {
            // The items that are not keys are computed from the group.
            let whole = keys.is_some();
            let mut keys = match keys.take() {
                Some(keys) => {
                    post.append(&mut plain);
                    keys
                }
                None => plain,
            };
            let agg_slots: Vec<Slot> = aggs.iter().map(|a| a.0).collect();
            let sources = keys.clone();
            let above = Above {
                held: &sources,
                slots: agg_slots.clone(),
                outer: self.outer,
                whole,
            };
            let mut computed = Vec::with_capacity(post.len());
            for (s, e) in post {
                self.group_subqueries(&e, &mut keys, &[])?;
                computed.push((s, above.rewrite(e)?));
            }
            let having = match having {
                Some(h) => {
                    self.group_subqueries(&h, &mut keys, &[])?;
                    Some(above.rewrite(h)?)
                }
                // A grouping without an aggregate.
                None if aggs.is_empty() => Some(Expr::Lit(Value::Bool(true))),
                None => None,
            };
            let mut readable = agg_slots;
            readable.extend(&output);
            readable.extend(sources.iter().map(|(s, _)| *s));
            let above = Above {
                held: &sources,
                slots: readable,
                outer: self.outer,
                whole: true,
            };
            let distinct = Above {
                held: &computed,
                slots: output.clone(),
                outer: self.outer,
                whole: true,
            };
            for ((e, _, _), Spanned(_, span)) in order.iter_mut().zip(c.order_by) {
                let x = std::mem::replace(e, Expr::Lit(Value::Null));
                *e = self.at(*span, |b| {
                    b.group_subqueries(&x, &mut keys, &output)?;
                    let x = above.rewrite(x)?;
                    if c.distinct {
                        b.subqueries_read(&x, &output)?;
                        return distinct.rewrite(x);
                    }
                    Ok(x)
                })?;
            }
            Project {
                items: keys,
                aggregates: aggs,
                post: computed,
                distinct: c.distinct,
                having,
                output,
            }
        } else {
            if c.distinct {
                let above = Above {
                    held: &plain,
                    slots: output.clone(),
                    outer: self.outer,
                    whole: true,
                };
                for ((e, _, _), Spanned(_, span)) in order.iter_mut().zip(c.order_by) {
                    let x = std::mem::replace(e, Expr::Lit(Value::Null));
                    *e = self.at(*span, |b| {
                        b.subqueries_read(&x, &output)?;
                        above.rewrite(x)
                    })?;
                }
            }
            Project {
                items: plain,
                aggregates: Vec::new(),
                post: Vec::new(),
                distinct: c.distinct,
                having: None,
                output,
            }
        };
        for (s, x) in &project.items {
            self.note_graph(*s, x);
        }
        if grouped || !project.items.is_empty() {
            self.parts.push(Part::Project(project));
        }
        if !order.is_empty() {
            self.parts.push(Part::Sort(sort_keys(order)));
        }
        self.unit_result = unit;
        self.columns = scope.clone();
        self.scope = scope;
        Ok(())
    }

    /// The keys of `GROUP BY` (GQ15): each element is a variable or a
    /// definition visible before the projection, or else the alias of an
    /// item without an aggregate. An item that is a key is taken out of `plain`.
    fn group_keys(
        &mut self,
        elements: &ast::GroupBy,
        scope: &[(Box<str>, Slot)],
        plain: &mut Vec<(Slot, Expr)>,
        post: &[(Slot, Expr)],
    ) -> Result<Vec<(Slot, Expr)>, Error> {
        gate("GQ15")?;
        let mut keys: Vec<(Slot, Expr)> = Vec::new();
        for Spanned(name, span) in elements {
            let of_rows = self.lookup(name).map(|s| (s, Expr::Slot(s)));
            let key = of_rows.or_else(|| self.constant(name).map(|s| (s, Expr::Const(s))));
            let at = match key {
                Some((s, e)) => {
                    if keys.iter().any(|(_, k)| *k == e) {
                        continue;
                    }
                    let at = plain.iter().position(|(_, x)| *x == e);
                    if at.is_none() {
                        let (kind, graph) = (self.slots[s].kind, self.slots[s].graph);
                        let out = self.hidden(kind, graph);
                        keys.push((out, e));
                    }
                    at
                }
                None => {
                    let Some((_, out)) = scope.iter().find(|(n, _)| n == name) else {
                        return Err(self.locate(undefined(name), *span));
                    };
                    if post.iter().any(|(s, _)| s == out) {
                        return Err(self.locate(
                            rule(&format!("the grouping key '{name}' holds an aggregate")),
                            *span,
                        ));
                    }
                    plain.iter().position(|(s, _)| s == out)
                }
            };
            if let Some(at) = at {
                keys.push(plain.remove(at));
            }
        }
        Ok(keys)
    }

    /// The sort keys `specs` of the projection with the columns `scope`:
    /// a result column hides a variable of its name. An aggregate reads the
    /// variables before the projection and joins `aggs`, unless it is there
    /// already.
    fn projected_sort_keys(
        &mut self,
        specs: &[Spanned<ast::SortSpec>],
        scope: &[(Box<str>, Slot)],
        aggs: &mut Vec<Agg>,
    ) -> Result<Vec<SortKey>, Error> {
        if specs.is_empty() {
            return Ok(Vec::new());
        }
        let before = self.scope.clone();
        self.scope.extend_from_slice(scope);
        let mut out = Vec::with_capacity(specs.len());
        for Spanned(spec, span) in specs {
            let known = aggs.len();
            let mut ctx = ExprCtx::aggregating(aggs).over(&before);
            let e = self
                .at(*span, |b| {
                    b.at(spec.key.1, |b| b.bind_expr(&spec.key.0, &mut ctx))
                })?
                .fold();
            let mut same: Vec<(Slot, Slot)> = Vec::new();
            let mut i = known;
            while i < aggs.len() {
                let (s, k, d, x) = &aggs[i];
                let first = aggs[..i]
                    .iter()
                    .find(|(_, k2, d2, x2)| (k, d, x) == (k2, d2, x2))
                    .map(|a| (*s, a.0));
                match first {
                    Some(pair) => {
                        same.push(pair);
                        aggs.remove(i);
                    }
                    None => i += 1,
                }
            }
            let e = super::statements::map_slots(e, &mut |s| {
                Expr::Slot(same.iter().find(|(a, _)| *a == s).map_or(s, |(_, b)| *b))
            });
            out.push((e, descending(spec), nulls_first(spec)));
        }
        self.scope = before;
        Ok(out)
    }

    /// Lets the subqueries of `e`, evaluated over a group, read the
    /// variables they use: each must be a grouping key, which the group then
    /// also holds in the variable's own slot, or one of `columns`.
    fn group_subqueries(
        &self,
        e: &Expr,
        keys: &mut Vec<(Slot, Expr)>,
        columns: &[Slot],
    ) -> Result<(), Error> {
        for s in self.subquery_reads(e) {
            if s < self.outer || columns.contains(&s) || keys.iter().any(|(k, _)| *k == s) {
                continue;
            }
            if !keys.iter().any(|(_, k)| *k == Expr::Slot(s)) {
                return Err(rule(&format!(
                    "a subquery outside an aggregate reads '{}', which is not a grouping key",
                    self.slots[s].name
                )));
            }
            keys.push((s, Expr::Slot(s)));
        }
        Ok(())
    }

    /// Fails when a subquery of the sort key `e` reads a variable that
    /// `DISTINCT` does not keep: one that is not in `columns`.
    fn subqueries_read(&self, e: &Expr, columns: &[Slot]) -> Result<(), Error> {
        match self
            .subquery_reads(e)
            .into_iter()
            .find(|s| *s >= self.outer && !columns.contains(s))
        {
            None => Ok(()),
            Some(s) => Err(rule(&format!(
                "a sort key after DISTINCT reads '{}', which is not a result column",
                self.slots[s].name
            ))),
        }
    }

    /// The variables that the subqueries of `e` read and do not declare.
    fn subquery_reads(&self, e: &Expr) -> Vec<Slot> {
        let mut out = Vec::new();
        e.walk(&mut |x| {
            if let Expr::Exists(i) | Expr::ValueQuery(i, _) | Expr::TableQuery(i, _) = x {
                out.extend(self.subquery_slots.get(*i).into_iter().flatten().copied());
            }
        });
        let own = e.lets();
        out.retain(|s| !own.contains(s));
        out
    }

    /// The keys of an `ORDER BY` statement, over the visible variables. An
    /// aggregate fails with 42000: there is no projection to compute it.
    pub(super) fn bind_order_by(&mut self, specs: &[Spanned<ast::SortSpec>]) -> Result<(), Error> {
        let mut keys = Vec::with_capacity(specs.len());
        for Spanned(spec, span) in specs {
            let e = self.at(*span, |b| b.bind_value(&spec.key))?;
            keys.push((e, descending(spec), nulls_first(spec)));
        }
        if !keys.is_empty() {
            self.parts.push(Part::Sort(sort_keys(keys)));
        }
        Ok(())
    }
}

fn descending(spec: &ast::SortSpec) -> bool {
    matches!(spec.ordering, Some(Spanned(ast::Ordering::Desc, _)))
}

/// `NULLS FIRST` or `NULLS LAST` (GA03), when it is written.
fn nulls_first(spec: &ast::SortSpec) -> Option<bool> {
    spec.null_ordering
        .as_ref()
        .map(|n| n.0 == ast::NullOrdering::First)
}
