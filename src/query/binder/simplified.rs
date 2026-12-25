//! Simplified path patterns (G039, G080–G082; rmp #579): `-/KNOWS+/->` is
//! rewritten to the path pattern it stands for before the pattern is bound,
//! so the binder, the planner and the matcher see full patterns only. The
//! elements it stands for are anonymous.
//!
//! A label, a conjunction or a negation of labels, and a union of these, is
//! one edge pattern in the default direction or in that of the override
//! around it; the other operators are those of path patterns. Each part keeps
//! the span of the text it comes from.
//
// Ported from zu @ a821319 crates/zu-query/src/parser.rs `parse_simplified`
// (Apache-2.0). Adapted: a rewriting of the syntax tree instead of a parser
// action, and a union of labels gives one edge pattern, since one edge has
// one label.

use std::borrow::Cow;

use super::Binder;
use super::statements::rule;
use crate::error::Error;
use crate::query::ast::{
    EdgeDirection, ElementPattern, ElementPatternFiller, GroupedPathPattern, LabelExpr,
    PathPatternExpr, SimplifiedExpr,
};
use crate::query::features::gate;
use crate::query::span::{Span, Spanned};

/// Whether `e` holds a simplified path pattern.
fn has_simplified(e: &PathPatternExpr) -> bool {
    match e {
        PathPatternExpr::Simplified(_) => true,
        PathPatternExpr::Element(_) => false,
        PathPatternExpr::Union(xs)
        | PathPatternExpr::Alternation(xs)
        | PathPatternExpr::Concat(xs) => xs.iter().any(|x| has_simplified(&x.0)),
        PathPatternExpr::Quantified { path: x, .. } | PathPatternExpr::Questioned(x) => {
            has_simplified(&x.0)
        }
        PathPatternExpr::Grouped(g) => has_simplified(&g.expr.0),
    }
}

/// The label expression that `e` is, if it stands for one edge in the
/// direction around it.
fn label(e: &SimplifiedExpr) -> Option<LabelExpr> {
    let sub = |x: &Spanned<SimplifiedExpr>| label(&x.0).map(|l| Box::new(Spanned(l, x.1)));
    Some(match e {
        SimplifiedExpr::Label(l) => LabelExpr::Label(l.clone()),
        SimplifiedExpr::Negation(x) => LabelExpr::Negation(sub(x)?),
        SimplifiedExpr::Conjunction(a, b) => LabelExpr::Conjunction(sub(a)?, sub(b)?),
        SimplifiedExpr::Parenthesized(x) => LabelExpr::Parenthesized(sub(x)?),
        SimplifiedExpr::Union(xs) => {
            let mut all = xs.iter().map(|x| label(&x.0).map(|l| Spanned(l, x.1)));
            let mut out = all.next()??;
            for x in all {
                let x = x?;
                let span = Span {
                    start: out.1.start,
                    end: x.1.end,
                };
                out = Spanned(LabelExpr::Disjunction(Box::new(out), Box::new(x)), span);
            }
            out.0
        }
        _ => return None,
    })
}

/// `e` as the path primary of a quantifier or a question mark.
fn primary(e: PathPatternExpr, span: Span) -> PathPatternExpr {
    match e {
        PathPatternExpr::Element(_) | PathPatternExpr::Grouped(_) => e,
        e => PathPatternExpr::Grouped(GroupedPathPattern {
            variable: None,
            mode: None,
            expr: Box::new(Spanned(e, span)),
            where_clause: None,
        }),
    }
}

impl Binder<'_> {
    /// `e` with every simplified path pattern written out.
    ///
    /// # Errors
    ///
    /// The gates of the forms; 42000 for a conjunction or a negation of
    /// something other than labels.
    pub(super) fn written_out<'e>(
        &self,
        e: &'e PathPatternExpr,
    ) -> Result<Cow<'e, PathPatternExpr>, Error> {
        if !has_simplified(e) {
            return Ok(Cow::Borrowed(e));
        }
        let each = |xs: &[Spanned<PathPatternExpr>]| {
            xs.iter()
                .map(|x| Ok(Spanned(self.written_out(&x.0)?.into_owned(), x.1)))
                .collect::<Result<Vec<_>, Error>>()
        };
        Ok(Cow::Owned(match e {
            PathPatternExpr::Element(_) => e.clone(),
            PathPatternExpr::Union(xs) => PathPatternExpr::Union(each(xs)?),
            PathPatternExpr::Alternation(xs) => PathPatternExpr::Alternation(each(xs)?),
            PathPatternExpr::Concat(xs) => PathPatternExpr::Concat(each(xs)?),
            PathPatternExpr::Quantified { path, quantifier } => PathPatternExpr::Quantified {
                path: Box::new(Spanned(self.written_out(&path.0)?.into_owned(), path.1)),
                quantifier: quantifier.clone(),
            },
            PathPatternExpr::Questioned(x) => PathPatternExpr::Questioned(Box::new(Spanned(
                self.written_out(&x.0)?.into_owned(),
                x.1,
            ))),
            PathPatternExpr::Grouped(g) => PathPatternExpr::Grouped(GroupedPathPattern {
                variable: g.variable.clone(),
                mode: g.mode.clone(),
                expr: Box::new(Spanned(self.written_out(&g.expr.0)?.into_owned(), g.expr.1)),
                where_clause: g.where_clause.clone(),
            }),
            PathPatternExpr::Simplified(s) => {
                // Full defaulting adds the undirected directions to basic
                // defaulting (graphglot @ dbdc680
                // `graphglot/ast/expressions.py`).
                gate(match s.direction {
                    EdgeDirection::Right | EdgeDirection::Left | EdgeDirection::AnyDirection => {
                        "G080"
                    }
                    _ => "G039",
                })
                .map_err(|e| self.locate(e, s.contents.1))?;
                let x = self.simplified(&s.contents.0, s.direction, s.contents.1)?;
                primary(x, s.contents.1)
            }
        }))
    }

    /// The path pattern `e` stands for, its labels in direction `dir`.
    fn simplified(
        &self,
        e: &SimplifiedExpr,
        dir: EdgeDirection,
        span: Span,
    ) -> Result<PathPatternExpr, Error> {
        if let Some(l) = label(e) {
            return Ok(PathPatternExpr::Element(ElementPattern::Edge {
                direction: dir,
                filler: ElementPatternFiller {
                    variable: None,
                    label: Some(Spanned(l, span)),
                    predicate: None,
                },
                abbreviated: false,
            }));
        }
        let each = |xs: &[Spanned<SimplifiedExpr>]| {
            xs.iter()
                .map(|x| Ok(Spanned(self.simplified(&x.0, dir, x.1)?, x.1)))
                .collect::<Result<Vec<_>, Error>>()
        };
        // A part of a concatenation or of a quantifier binds tighter than
        // the union it may be.
        let tight = |x: &Spanned<SimplifiedExpr>| -> Result<_, Error> {
            Ok(Spanned(primary(self.simplified(&x.0, dir, x.1)?, x.1), x.1))
        };
        Ok(match e {
            SimplifiedExpr::Union(xs) => PathPatternExpr::Union(each(xs)?),
            SimplifiedExpr::MultisetAlternation(xs) => PathPatternExpr::Alternation(each(xs)?),
            SimplifiedExpr::Concat(a, b) => PathPatternExpr::Concat(vec![tight(a)?, tight(b)?]),
            SimplifiedExpr::Quantified { expr, quantifier } => PathPatternExpr::Quantified {
                path: Box::new(tight(expr)?),
                quantifier: quantifier.clone(),
            },
            SimplifiedExpr::Questioned(x) => PathPatternExpr::Questioned(Box::new(tight(x)?)),
            SimplifiedExpr::Parenthesized(x) => tight(x)?.0,
            SimplifiedExpr::DirectionOverride { direction, expr } => {
                gate(match direction {
                    EdgeDirection::Right | EdgeDirection::Left | EdgeDirection::AnyDirection => {
                        "G082"
                    }
                    _ => "G081",
                })
                .map_err(|e| self.locate(e, span))?;
                self.simplified(&expr.0, *direction, expr.1)?
            }
            SimplifiedExpr::Conjunction(..) | SimplifiedExpr::Negation(_) => {
                return Err(self.locate(
                    rule("a conjunction or a negation in a simplified path pattern takes labels"),
                    span,
                ));
            }
            SimplifiedExpr::Label(_) => {
                return Err(crate::query::expr::internal("a label without an edge"));
            }
        })
    }
}
