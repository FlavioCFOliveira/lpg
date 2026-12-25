//! Binding of the operators over graph elements (rmp #546): `ELEMENT_ID`
//! and the predicates `IS LABELED`, `IS SOURCE OF`, `IS DESTINATION OF`,
//! `ALL_DIFFERENT`, `SAME` and `PROPERTY_EXISTS`.

use super::Binder;
use super::statements::rule;
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::ast;
use crate::query::bound::{Degree, Ty, VarKind};
use crate::query::expr::graph::GraphOp;
use crate::query::expr::{Expr, LabelTest};
use crate::query::features::{gate, unsupported};
use crate::query::span::Spanned;

/// `e`, negated when `not` holds.
fn negated(e: Expr, not: bool) -> Expr {
    if not { Expr::Not(Box::new(e)) } else { e }
}

impl Binder<'_> {
    /// The reference to the element variable `v`, of `kind` when one is
    /// needed. A variable that holds a value of a dynamic type is checked
    /// when a row is evaluated.
    fn element_ref(
        &mut self,
        v: &Spanned<ast::Ident>,
        kind: Option<VarKind>,
    ) -> Result<Expr, Error> {
        self.at(v.1, |b| {
            let Some(s) = b.lookup(&v.0) else {
                // A definition, whose value is checked when it is read.
                return b.variable(&v.0);
            };
            let s = b.element_of(s).unwrap_or(s);
            let info = &b.slots[s];
            if info.degree == Degree::Group {
                return Err(Error::new(
                    codes::C22G13,
                    format!(
                        "invalid group variable value: the group variable '{}' is not one element",
                        info.name
                    ),
                ));
            }
            let ok = match (kind, info.ty) {
                (_, Ty::Any) | (None, Ty::Node | Ty::Edge) => true,
                (Some(k), Ty::Node) => k == VarKind::Node,
                (Some(k), Ty::Edge) => k == VarKind::Edge,
            };
            if !ok {
                return Err(rule(&format!(
                    "'{}' is not {} variable",
                    v.0,
                    match kind {
                        Some(VarKind::Node) => "a node",
                        Some(VarKind::Edge) => "an edge",
                        _ => "a node or edge",
                    }
                )));
            }
            Ok(Expr::Slot(s))
        })
    }

    /// `ELEMENT_ID(v)` (G100).
    pub(super) fn bind_element_id(&mut self, v: &Spanned<ast::Ident>) -> Result<Expr, Error> {
        gate("G100")?;
        Ok(Expr::Graph(
            GraphOp::ElementId,
            vec![self.element_ref(v, None)?],
        ))
    }

    /// The edge of `IS SOURCE OF` and `IS DESTINATION OF` (G112).
    pub(super) fn endpoint_edge(&mut self, edge: &Spanned<ast::Ident>) -> Result<Expr, Error> {
        gate("G112")?;
        self.element_ref(edge, Some(VarKind::Edge))
    }

    /// The label test `l` of the operand `of`: over labels for a node, edge
    /// types for an edge, and either for a value whose type is known only
    /// when a row is evaluated (a label and an edge type of one name have
    /// different tokens).
    pub(super) fn label_test_of(
        &mut self,
        of: &Expr,
        l: &Spanned<ast::LabelExpr>,
    ) -> Result<LabelTest, Error> {
        let ty = match of {
            Expr::Slot(s) => self.slots[*s].ty,
            _ => Ty::Any,
        };
        let test = self.at(l.1, |b| b.label_test(&l.0, ty == Ty::Edge))?;
        Ok(if ty == Ty::Any {
            self.either_kind(test)
        } else {
            test
        })
    }

    fn either_kind(&self, t: LabelTest) -> LabelTest {
        let b = |t: Box<LabelTest>| Box::new(self.either_kind(*t));
        match t {
            LabelTest::Label(t) => {
                let edge = LabelTest::Label(self.tok(TokenKind::EdgeType, &t.name));
                LabelTest::Or(Box::new(LabelTest::Label(t)), Box::new(edge))
            }
            LabelTest::And(x, y) => LabelTest::And(b(x), b(y)),
            LabelTest::Or(x, y) => LabelTest::Or(b(x), b(y)),
            LabelTest::Not(x) => LabelTest::Not(b(x)),
            LabelTest::Any => LabelTest::Any,
        }
    }

    /// The predicates over element variables.
    pub(super) fn bind_element_predicate(&mut self, p: &ast::Predicate) -> Result<Expr, Error> {
        use ast::Predicate as P;
        let (code, name, op, args) = match p {
            P::Labeled {
                element,
                not,
                label,
            } => {
                gate("G111")?;
                let x = self.element_ref(element, None)?;
                let test = self.label_test_of(&x, label)?;
                return Ok(negated(Expr::Labels(Box::new(x), test), *not));
            }
            P::Source { node, not, edge } | P::Destination { node, not, edge } => {
                let n = self.element_ref(node, Some(VarKind::Node))?;
                let e = self.endpoint_edge(edge)?;
                let op = GraphOp::Endpoint(matches!(p, P::Source { .. }));
                return Ok(negated(Expr::Graph(op, vec![n, e]), *not));
            }
            P::AllDifferent(xs) => ("G113", "ALL_DIFFERENT", GraphOp::AllDifferent, xs),
            P::Same(xs) => ("G114", "SAME", GraphOp::Same, xs),
            P::PropertyExists { element, property } => {
                gate("G115")?;
                let x = self.element_ref(element, None)?;
                let key = self.tok(TokenKind::PropertyKey, &property.0);
                return Ok(Expr::Graph(GraphOp::PropertyExists(key), vec![x]));
            }
            P::Directed { edge, not } => {
                gate("G110")?;
                let e = self.element_ref(edge, Some(VarKind::Edge))?;
                return Ok(negated(Expr::Graph(GraphOp::Directed, vec![e]), *not));
            }
            P::ValueType { .. } => return Err(unsupported("GA06")),
            P::Exists(_) | P::Null { .. } => {
                return Err(rule("a predicate that is not over element variables"));
            }
        };
        gate(code)?;
        if args.len() < 2 {
            return Err(rule(&format!("{name} needs at least two elements")));
        }
        let args = args
            .iter()
            .map(|v| self.element_ref(v, None))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Expr::Graph(op, args))
    }
}
