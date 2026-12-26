//! Binding of the constructs that nest a pipeline in another one: composite
//! queries (GQ02 to GQ07, rmp #552), `YIELD` and `OPTIONAL { … }` of `MATCH`
//! statements (GQ19, GQ21, rmp #553), and inline procedure calls (GP01 to
//! GP03, rmp #554).
//
// Ported from zu @ a821319 crates/zu-query/src/binder.rs
// `agree_on_columns`, `bind_yield`, `optional_body`, `kept_with_nulls`,
// `bind_call_inline`, `splicable` and `bind_call_result` (Apache-2.0).
// Adapted: a nested pipeline is a part of the outer one over the same frame
// of slots, and zu's bodies that cannot be spliced, which it refuses, run once
// per row.

use super::Binder;
use super::statements::{rule, undefined};
use crate::error::Error;
use crate::query::ast;
use crate::query::bound::{Combination, Part, Project, SlotNames, Ty, VarKind};
use crate::query::expr::{Expr, Slot};
use crate::query::features::gate;
use crate::query::span::{Span, Spanned};
use crate::types::Value;

/// A bound operand of a composite query.
pub(super) struct Operand {
    parts: Vec<Part>,
    columns: Vec<(Box<str>, Slot)>,
    /// Whether it has rows without a column.
    unit: bool,
    /// The names of its variables ([`Part::Combine`]).
    pub(super) names: SlotNames,
}

/// The bound operands of a composite query so far. The operator applies from
/// left to right.
pub(super) struct Chain {
    op: Combination,
    /// Per operand, its parts and its columns, in the order of `columns`.
    operands: Vec<(Vec<Part>, Vec<Slot>)>,
    names: Vec<SlotNames>,
    /// The columns of the first operand, which name those of the result.
    columns: Vec<(Box<str>, Slot)>,
    unit: bool,
}

impl Chain {
    pub(super) fn new(op: Combination, first: Operand) -> Chain {
        let slots = first.columns.iter().map(|(_, s)| *s).collect();
        Chain {
            op,
            operands: vec![(first.parts, slots)],
            names: vec![first.names],
            columns: first.columns,
            unit: first.unit,
        }
    }
}

/// The part that makes one row without columns of any table, after its last
/// row.
pub(super) fn unit_row() -> Part {
    Part::Project(Project {
        items: Vec::new(),
        aggregates: Vec::new(),
        post: Vec::new(),
        distinct: false,
        having: Some(Expr::Lit(Value::Bool(true))),
        output: Vec::new(),
    })
}

/// Whether `parts`, run once per row, give what they give in the outer
/// pipeline: no part looks at more than one row, and none writes.
fn row_wise(parts: &[Part]) -> bool {
    parts.iter().all(|p| match p {
        Part::Match { .. } | Part::Filter(_) | Part::For { .. } | Part::Nested { .. } => true,
        Part::Project(p) => p.aggregates.is_empty() && p.having.is_none() && !p.distinct,
        _ => false,
    })
}

impl Binder<'_> {
    /// The operator of a composite query, which is the same between all its
    /// operands. `UNION`, `EXCEPT` and `INTERSECT` mean `DISTINCT` without a
    /// quantifier.
    ///
    /// ISO/IEC 39075 14.2 Syntax Rule 3, as graphglot @ dbdc680 cites it
    /// (`graphglot/analysis/rules/structural_rules.py`); Neo4j and GoogleSQL
    /// refuse a mixture too. An operand in braces, or one after `NEXT`, is a
    /// composite query of its own.
    pub(super) fn conjunction<'c>(
        &mut self,
        conjunctions: impl Iterator<Item = &'c Spanned<ast::QueryConjunction>>,
    ) -> Result<Combination, Error> {
        use ast::SetOpKind as K;
        let mut op = None;
        for Spanned(conjunction, span) in conjunctions {
            let (code, own) = match conjunction {
                ast::QueryConjunction::Otherwise => ("GQ02", Combination::Otherwise),
                ast::QueryConjunction::SetOp { kind, quantifier } => {
                    let all = *quantifier == Some(ast::SetQuantifier::All);
                    match kind {
                        K::Union => ("GQ03", Combination::Union(all)),
                        K::Except if all => ("GQ05", Combination::Except(true)),
                        K::Except => ("GQ04", Combination::Except(false)),
                        K::Intersect if all => ("GQ07", Combination::Intersect(true)),
                        K::Intersect => ("GQ06", Combination::Intersect(false)),
                    }
                }
            };
            self.at(*span, |_| gate(code))?;
            if op.is_some_and(|o| o != own) {
                return Err(self.locate(
                    rule(
                        "a composite query with different operators; put braces around the \
                         operands that belong together",
                    ),
                    *span,
                ));
            }
            op = Some(own);
        }
        op.ok_or_else(|| rule("a composite query without an operator"))
    }

    /// Adds the operand `right`, after the operator at `span`, to `chain`. The
    /// result columns of the operands agree by name, and the result has the
    /// order of the first ones.
    pub(super) fn add_operand(
        &mut self,
        span: Span,
        chain: &mut Chain,
        right: Operand,
    ) -> Result<(), Error> {
        let (lc, rc) = (&chain.columns, right.columns);
        if (lc.is_empty() && !chain.unit) || (rc.is_empty() && !right.unit) {
            return Err(self.locate(
                rule("an operand of a composite query without a result"),
                span,
            ));
        }
        let slots: Vec<Slot> = lc
            .iter()
            .filter_map(|(name, _)| rc.iter().find(|(n, _)| n == name))
            .map(|(_, s)| *s)
            .collect();
        if slots.len() != lc.len() || lc.len() != rc.len() {
            return Err(self.locate(
                rule("the operands of a composite query have different column names"),
                span,
            ));
        }
        chain.operands.push((right.parts, slots));
        chain.names.push(right.names);
        Ok(())
    }

    /// Ends a composite query: the result of `chain` is that of the
    /// statement. A column has the type and the graph of the operands' columns
    /// where they agree.
    pub(super) fn composed(&mut self, chain: Chain) {
        let mut out = Vec::with_capacity(chain.columns.len());
        for (i, (name, first)) in chain.columns.into_iter().enumerate() {
            let a = &self.slots[first];
            let (mut kind, mut ty, mut graph) = (a.kind, a.ty, a.graph);
            for (_, slots) in &chain.operands[1..] {
                let b = &self.slots[slots[i]];
                if (kind, ty) != (b.kind, b.ty) {
                    (kind, ty) = (VarKind::Value, Ty::Any);
                }
                graph = graph.filter(|_| graph == b.graph);
            }
            let s = self.slot(&name, kind, ty, graph);
            out.push((name, s));
        }
        self.parts.push(Part::Combine {
            op: chain.op,
            operands: chain.operands,
            names: chain.names,
            columns: out.iter().map(|(_, s)| *s).collect(),
        });
        self.unit_result = chain.unit;
        self.columns.clone_from(&out);
        self.scope = out;
    }

    /// Binds an operand with `f` over the incoming scope. `USE` in it does
    /// not reach the other one.
    pub(super) fn operand(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<(), Error>,
    ) -> Result<Operand, Error> {
        let many = !self.one_row();
        let many = std::mem::replace(&mut self.many, many);
        let parts = std::mem::take(&mut self.parts);
        let graph = self.current_graph;
        self.unit_result = false;
        self.columns.clear();
        let wrote = std::mem::replace(&mut self.writes, false);
        let r = f(self);
        let writes = std::mem::replace(&mut self.writes, wrote);
        self.current_graph = graph;
        let own = std::mem::replace(&mut self.parts, parts);
        self.many = many;
        r?;
        if writes {
            return Err(rule("an operand of a composite query may not modify data"));
        }
        Ok(Operand {
            parts: own,
            columns: std::mem::take(&mut self.columns),
            unit: std::mem::take(&mut self.unit_result),
            names: SlotNames::default(),
        })
    }

    /// The variables that `YIELD names` keeps of the `new` ones of a graph
    /// pattern (GQ19). A variable bound before the pattern, one of `read`,
    /// can be named and stays visible either way.
    pub(super) fn pattern_yield(
        &self,
        names: &[Spanned<ast::Ident>],
        new: &[(Box<str>, Slot)],
        read: &[Slot],
    ) -> Result<Vec<(Box<str>, Slot)>, Error> {
        gate("GQ19")?;
        for (i, Spanned(name, span)) in names.iter().enumerate() {
            if names[..i].iter().any(|n| n.0 == *name) {
                return Err(self.locate(
                    rule(&format!("the variable '{name}' is yielded twice")),
                    *span,
                ));
            }
            let known = new.iter().any(|(n, _)| n == name)
                || self
                    .scope
                    .iter()
                    .rev()
                    .find(|(n, _)| n == name)
                    .is_some_and(|(_, s)| read.contains(s));
            if !known {
                return Err(self.locate(undefined(name), *span));
            }
        }
        Ok(new
            .iter()
            .filter(|(n, _)| names.iter().any(|x| x.0 == *n))
            .cloned()
            .collect())
    }

    /// `OPTIONAL { MATCH … MATCH … }` (GQ21): one unit per incoming row.
    pub(super) fn bind_optional_block(
        &mut self,
        stmts: &[Spanned<ast::MatchStatement>],
    ) -> Result<(), Error> {
        gate("GQ21")?;
        let (before, first) = (self.scope.len(), self.next);
        let outer = std::mem::take(&mut self.parts);
        let r = stmts
            .iter()
            .try_for_each(|Spanned(m, span)| self.at(*span, |b| b.bind_match(m, false)));
        let mut parts = std::mem::replace(&mut self.parts, outer);
        r?;
        let mut new = self.scope.split_off(before);
        parts.extend(self.own_slots(&mut new, |s| s < first));
        self.parts.push(Part::Nested {
            optional: true,
            parts,
            nulls: new.iter().map(|(_, s)| *s).collect(),
        });
        self.scope.append(&mut new);
        Ok(())
    }

    /// Gives a slot of its own to each of the `new` variables of an `OPTIONAL`
    /// whose slot is `held` by the incoming row: a second name of a node bound
    /// before, as `m` in `(n) (m)`. Without rows, the variable is NULL and the
    /// node stays (rmp #633). Returns the part that copies the values, which
    /// runs over the rows of the operand.
    pub(super) fn own_slots(
        &mut self,
        new: &mut [(Box<str>, Slot)],
        held: impl Fn(Slot) -> bool,
    ) -> Option<Part> {
        let mut items = Vec::new();
        for (name, s) in new.iter_mut().filter(|(_, s)| held(*s)) {
            let (kind, ty, graph) = (self.slots[*s].kind, self.slots[*s].ty, self.slots[*s].graph);
            let own = self.slot(name, kind, ty, graph);
            items.push((own, Expr::Slot(*s)));
            *s = own;
        }
        (!items.is_empty()).then(|| {
            Part::Project(Project {
                output: items.iter().map(|(s, _)| *s).collect(),
                items,
                aggregates: Vec::new(),
                post: Vec::new(),
                distinct: false,
                having: None,
            })
        })
    }

    /// The statement `CALL …`, or several of them, which the parser reads as
    /// catalog-modifying statements (TS-19 Ambiguities). The result of a lone
    /// one is the columns it yields, as Neo4j's standalone `CALL` returns the
    /// procedure's columns; several have none.
    pub(super) fn bind_calls(
        &mut self,
        list: &[Spanned<ast::CatalogModifyingStatement>],
    ) -> Result<(), Error> {
        let lone = list.len() == 1;
        for Spanned(c, span) in list {
            let ast::CatalogModifyingStatement::Call(c) = c else {
                return Err(rule("a catalog-modifying statement among calls"));
            };
            let columns = self.at(*span, |b| b.bind_call(c, !lone))?;
            if lone {
                self.columns = columns;
            }
        }
        Ok(())
    }

    /// `[OPTIONAL] CALL [(x, …)] { … }`: the body runs once per row, over
    /// every visible variable (GP02) or those listed (GP03), and its result
    /// columns join the row. A body without a result keeps the row. Returns
    /// the columns.
    pub(super) fn bind_inline_call(
        &mut self,
        c: &ast::InlineProcedureCall,
        optional: bool,
    ) -> Result<Vec<(Box<str>, Slot)>, Error> {
        gate("GP01")?;
        gate(if c.scope.is_some() { "GP03" } else { "GP02" })?;
        let visible = match &c.scope {
            None => self.scope.clone(),
            Some(names) => {
                let mut out: Vec<(Box<str>, Slot)> = Vec::with_capacity(names.len());
                for Spanned(name, span) in names {
                    let Some(s) = self.lookup(name) else {
                        // A definition is visible in every body inside its own.
                        if self.constant(name).is_some() {
                            continue;
                        }
                        return Err(self.locate(undefined(name), *span));
                    };
                    if !out.iter().any(|(n, _)| n == name) {
                        out.push((name.clone(), s));
                    }
                }
                out
            }
        };
        let scope = std::mem::replace(&mut self.scope, visible);
        let outer_parts = std::mem::take(&mut self.parts);
        let many = std::mem::replace(&mut self.many, false);
        let outer_columns = std::mem::take(&mut self.columns);
        let outer = std::mem::replace(&mut self.outer, self.next);
        let graph = self.current_graph;
        // The body may write where the statement may: a nested query checks
        // its writes itself (`Binder::bind_query_body`).
        let reads_only = std::mem::replace(&mut self.reads_only, false);
        let wrote = std::mem::replace(&mut self.writes, false);
        let unit = std::mem::replace(&mut self.unit_result, false);
        let r = self.at(c.procedure.1, |b| b.bind_body(&c.procedure.0, true));
        let rows = std::mem::replace(&mut self.unit_result, unit);
        let writes = self.writes;
        self.writes |= wrote;
        self.reads_only = reads_only;
        self.current_graph = graph;
        self.outer = outer;
        self.many = many;
        self.scope = scope;
        let columns = std::mem::replace(&mut self.columns, outer_columns);
        let mut body = std::mem::replace(&mut self.parts, outer_parts);
        r?;
        for (name, _) in &columns {
            if self.scope.iter().any(|(n, _)| n == name) {
                return Err(rule(&format!("the variable '{name}' is already bound")));
            }
        }
        if columns.is_empty() && !rows {
            body.push(unit_row());
        }
        if optional {
            // A row without a match has NULL there.
            for (_, s) in &columns {
                self.known_graphs.remove(s);
            }
        }
        if !optional && !writes && row_wise(&body) {
            self.parts.append(&mut body);
        } else {
            self.parts.push(Part::Nested {
                optional,
                parts: body,
                nulls: columns.iter().map(|(_, s)| *s).collect(),
            });
        }
        self.scope.extend_from_slice(&columns);
        Ok(columns)
    }
}
