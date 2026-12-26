//! Binding of value expressions, literals and functions (rmp #43, with
//! the expression form of #42).

use std::collections::BTreeSet;

use super::Binder;
use super::statements::rule;
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::aggregate::AggKind;
use crate::query::ast;
use crate::query::bound::{Name, Part, VarKind};
use crate::query::expr::typed::Conversion;
use crate::query::expr::{ArithOp, CmpOp, Expr, LabelTest, Slot, Tok, Truth, When, invalid_type};
use crate::query::features::gate;
use crate::query::functions::{Func, Math};
use crate::query::span::Spanned;
use crate::sync::Arc;
use crate::types::duration::interval;
use crate::types::{Decimal, IsoDuration, Value, numeric, temporal};

/// Where an expression is bound: whether aggregates may appear, and the
/// aggregates found so far.
pub(super) struct ExprCtx<'x> {
    aggs: Option<&'x mut Vec<(Slot, AggKind, bool, Expr)>>,
    in_aggregate: bool,
    /// Whether the expression holds an aggregate.
    pub(super) saw_aggregate: bool,
    /// The scope of the aggregates' arguments, when it is another one.
    over: Option<&'x [(Box<str>, Slot)]>,
}

impl<'x> ExprCtx<'x> {
    /// A context where aggregates are collected into `aggs`.
    pub(super) fn aggregating(aggs: &'x mut Vec<(Slot, AggKind, bool, Expr)>) -> ExprCtx<'x> {
        ExprCtx {
            aggs: Some(aggs),
            in_aggregate: false,
            saw_aggregate: false,
            over: None,
        }
    }

    /// The same, with the arguments of the aggregates bound over `scope`.
    pub(super) fn over(self, scope: &'x [(Box<str>, Slot)]) -> ExprCtx<'x> {
        ExprCtx {
            over: Some(scope),
            ..self
        }
    }

    /// A context without aggregates.
    pub(super) fn plain() -> ExprCtx<'static> {
        ExprCtx {
            aggs: None,
            in_aggregate: false,
            saw_aggregate: false,
            over: None,
        }
    }
}

/// The digits of a numeric literal, without its underscores.
fn digits(text: &str) -> String {
    text.chars().filter(|c| *c != '_').collect()
}

fn literal_out_of_range(text: &str) -> Error {
    Error::new(codes::C22003, format!("numeric value out of range: {text}"))
}

/// The value of the unsigned integer that `text` writes in `radix`, with the
/// gate of the radix (GL01 to GL03): the one reader of every place that
/// takes one.
///
/// The radixes are those of zu @ `a821319` `crates/zu-query/src/lexer.rs`
/// (`radix_of`, `lex_radix_integer`), whose values stop at INT64.
///
/// # Errors
///
/// 22003 above the largest value of UINT256 (IL010).
pub(super) fn unsigned(text: &str, radix: u32) -> Result<Value, Error> {
    match radix {
        16 => gate("GL01")?,
        8 => gate("GL02")?,
        2 => gate("GL03")?,
        _ => {}
    }
    let all = digits(text);
    let significant = all.trim_start_matches('0');
    if significant.is_empty() {
        return Ok(Value::Int(0));
    }
    // UINT256 has 256 digits in radix 2.
    if significant.len() > 256 {
        return Err(literal_out_of_range(text));
    }
    num_bigint::BigInt::parse_bytes(significant.as_bytes(), radix)
        .and_then(numeric::int)
        .ok_or_else(|| literal_out_of_range(text))
}

/// [`unsigned`] where only an INT64 has a meaning: a count, a quantifier.
///
/// # Errors
///
/// 22003 above the INT64 maximum.
pub(super) fn unsigned_count(i: &ast::UnsignedInteger) -> Result<i64, Error> {
    match unsigned(&i.digits, i.radix)? {
        Value::Int(n) => Ok(n),
        _ => Err(literal_out_of_range(&i.digits)),
    }
}

/// The literal `9 223 372 036 854 775 808`, whose negation is `INT64`
/// minimum (IL010).
fn is_min_magnitude(e: &ast::Expr) -> bool {
    match e {
        ast::Expr::Literal(ast::Literal::Numeric(n)) => {
            n.kind == ast::NumericLiteralKind::Integer(10)
                && n.text.chars().filter(|c| *c != '_').collect::<String>() == "9223372036854775808"
        }
        _ => false,
    }
}

impl Binder<'_> {
    /// Binds a value expression where aggregates are not allowed, and
    /// folds its constant parts.
    pub(super) fn bind_value(&mut self, e: &Spanned<ast::Expr>) -> Result<Expr, Error> {
        let mut ctx = ExprCtx::plain();
        let x = self.at(e.1, |b| b.bind_expr(&e.0, &mut ctx))?;
        Ok(x.fold())
    }

    fn sub(&mut self, e: &Spanned<ast::Expr>, ctx: &mut ExprCtx<'_>) -> Result<Box<Expr>, Error> {
        let x = self.at(e.1, |b| b.bind_expr(&e.0, ctx))?;
        Ok(Box::new(x))
    }

    /// Binds a search condition (`WHERE`): a value expression that must
    /// be boolean ([`Binder::boolean`]).
    pub(super) fn bind_condition(&mut self, e: &Spanned<ast::Expr>) -> Result<Expr, Error> {
        let x = self.bind_value(e)?;
        self.at(e.1, |b| b.boolean(&x, "WHERE"))?;
        Ok(x)
    }

    /// Fails with 42000 when `e` cannot be a boolean by its static type: a
    /// literal that is not a boolean, or a node or edge reference (TS-19
    /// Narrowing: `GQL.g4` accepts `NOT 1`). The check is made when the
    /// statement is compiled, so it is a syntax rule violation, as
    /// opengql/tck expects (`Boolean1.feature`, `Boolean2.feature`,
    /// `Boolean4.feature`: 42000), not the data exception 22G03 that the
    /// same operands raise at run time.
    pub(super) fn boolean(&self, e: &Expr, op: &str) -> Result<(), Error> {
        let what = match e {
            Expr::Lit(Value::Bool(_) | Value::Null) => return Ok(()),
            Expr::Lit(v) => crate::query::expr::type_name(v).to_string(),
            // A list constructor is folded only after binding (rmp #202).
            Expr::Call(Func::List, _) => "LIST".to_string(),
            Expr::Each(_, None, _) => "LIST".to_string(),
            Expr::Record(_) => "RECORD".to_string(),
            Expr::Slot(s) => match self.slots[*s].ty {
                crate::query::bound::Ty::Node => "a node reference".to_string(),
                crate::query::bound::Ty::Edge => "an edge reference".to_string(),
                crate::query::bound::Ty::Any => return Ok(()),
            },
            _ => return Ok(()),
        };
        Err(rule(&format!("{op} needs BOOLEAN operands, not {what}")))
    }

    pub(super) fn bind_expr(
        &mut self,
        e: &ast::Expr,
        ctx: &mut ExprCtx<'_>,
    ) -> Result<Expr, Error> {
        use ast::Expr as A;
        Ok(match e {
            A::Unary { op, child } => match op.0 {
                ast::UnaryOp::Plus => {
                    let x = self.sub(child, ctx)?;
                    self.over_each([x], |[x]| Expr::Pos(x))?
                }
                ast::UnaryOp::Minus if is_min_magnitude(&child.0) => {
                    Expr::Lit(Value::Int(i64::MIN))
                }
                ast::UnaryOp::Minus => {
                    let x = self.sub(child, ctx)?;
                    self.over_each([x], |[x]| Expr::Neg(x))?
                }
                ast::UnaryOp::Not => {
                    let x = self.sub(child, ctx)?;
                    self.boolean(&x, "NOT")?;
                    Expr::Not(x)
                }
            },
            A::Binary { op, left, right } => {
                let (l, r) = (self.sub(left, ctx)?, self.sub(right, ctx)?);
                use ast::BinaryOp as B;
                if matches!(op.0, B::Eq | B::Ne | B::Lt | B::Gt | B::Le | B::Ge) {
                    self.comparable(&l, &r)?;
                }
                let arith =
                    |b: &Self, op, l, r| b.over_each([l, r], |[l, r]| Expr::Arith(op, l, r));
                match op.0 {
                    ast::BinaryOp::Mul => arith(self, ArithOp::Mul, l, r)?,
                    ast::BinaryOp::Div => arith(self, ArithOp::Div, l, r)?,
                    ast::BinaryOp::Add => arith(self, ArithOp::Add, l, r)?,
                    ast::BinaryOp::Sub => arith(self, ArithOp::Sub, l, r)?,
                    // A list beside a list of elements' values is joined to it.
                    ast::BinaryOp::Concat if is_list(&l) || is_list(&r) => Expr::Concat(l, r),
                    ast::BinaryOp::Concat => self.over_each([l, r], |[l, r]| Expr::Concat(l, r))?,
                    ast::BinaryOp::Eq => compare(CmpOp::Eq, l, r)?,
                    ast::BinaryOp::Ne => compare(CmpOp::Ne, l, r)?,
                    ast::BinaryOp::Lt => compare(CmpOp::Lt, l, r)?,
                    ast::BinaryOp::Gt => compare(CmpOp::Gt, l, r)?,
                    ast::BinaryOp::Le => compare(CmpOp::Le, l, r)?,
                    ast::BinaryOp::Ge => compare(CmpOp::Ge, l, r)?,
                    ast::BinaryOp::And => {
                        self.boolean(&l, "AND")?;
                        self.boolean(&r, "AND")?;
                        Expr::And(l, r)
                    }
                    ast::BinaryOp::Or => {
                        self.boolean(&l, "OR")?;
                        self.boolean(&r, "OR")?;
                        Expr::Or(l, r)
                    }
                    ast::BinaryOp::Xor => {
                        gate("GE07")?;
                        self.boolean(&l, "XOR")?;
                        self.boolean(&r, "XOR")?;
                        Expr::Xor(l, r)
                    }
                }
            }
            A::IsTruth { expr, not, value } => {
                let x = self.sub(expr, ctx)?;
                self.boolean(&x, "IS")?;
                let t = match value {
                    ast::TruthValue::True => Truth::True,
                    ast::TruthValue::False => Truth::False,
                    ast::TruthValue::Unknown => Truth::Unknown,
                };
                Expr::IsTruth(x, *not, t)
            }
            A::IsNormalized { expr, not, form } => Expr::IsNormalized(
                self.sub(expr, ctx)?,
                *not,
                form.unwrap_or(ast::NormalForm::Nfc),
            ),
            A::Predicate(p) => match p {
                ast::Predicate::Exists(x) => self.bind_exists(x)?,
                ast::Predicate::Null { expr, not } => Expr::IsNull(self.sub(expr, ctx)?, *not),
                ast::Predicate::ValueType {
                    expr,
                    not,
                    value_type,
                    ..
                } => {
                    gate("GA06")?;
                    let x = self.sub(expr, ctx)?;
                    let t = self.at(value_type.1, |b| b.value_type(&value_type.0))?;
                    Expr::IsTyped(x, *not, Arc::new(t))
                }
                p => self.bind_element_predicate(p)?,
            },
            A::Graph(g) => self.at(g.1, |b| b.graph_value(&g.0))?,
            A::BindingTable(t) => self.at(t.1, |b| b.table_value(&t.0))?,
            A::Function(f) => self.bind_function(f, ctx)?,
            A::Aggregate(a) => self.bind_aggregate(a, ctx)?,
            A::Literal(ast::Literal::List { elements, .. }) => {
                // listValueConstructorByEnumeration (GV50, rmp #202):
                // `LIST` and `ARRAY` are synonyms; the elements are value
                // expressions, folded to a literal when all are constant.
                gate("GV50")?;
                let mut out = Vec::with_capacity(elements.len());
                for x in elements {
                    out.push(*self.sub(x, ctx)?);
                }
                Expr::Call(Func::List, out)
            }
            A::Literal(ast::Literal::Record(fields)) => {
                gate("GV45")?;
                self.record(fields, ctx)?
            }
            A::Literal(l) => Expr::Lit(self.literal(l)?),
            A::Parameter(p) => self.parameter(p),
            A::SessionUser => Expr::SessionUser,
            A::Variable(v) => self.variable(v)?,
            A::Property { source, name } => {
                let src = self.sub(source, ctx)?;
                // Of a group variable, the list of its elements' (GQ17).
                let src = self.of_each(src)?;
                if matches!(*src, Expr::Each(_, None, _)) {
                    let key = self.tok(TokenKind::PropertyKey, &name.0);
                    return self.over_each([src], |[x]| Expr::Prop(x, key));
                }
                if let Expr::Slot(s) = *src
                    && self.slots[s].kind == VarKind::Value
                    && self.slots[s].ty != crate::query::bound::Ty::Any
                {
                    return Err(invalid_type(&format!(
                        "a property of the value '{}'",
                        self.slots[s].name
                    )));
                }
                Expr::Prop(src, self.tok(TokenKind::PropertyKey, &name.0))
            }
            A::Parenthesized(x) => *self.sub(x, ctx)?,
            A::Path(elements) => {
                gate("GE06")?;
                let mut args = Vec::with_capacity(elements.len());
                for x in elements {
                    args.push(*self.sub(x, ctx)?);
                }
                Expr::Call(Func::PathValue, args)
            }
            A::ValueQuery(p) => self.at(p.1, |b| b.bind_value_query(&p.0))?,
            A::Case(c) => self.bind_case(c, ctx)?,
            A::Cast { operand, target } => {
                gate("GA05")?;
                let x = self.sub(operand, ctx)?;
                let t = self.at(target.1, |b| b.value_type(&target.0))?;
                Expr::Convert(x, Conversion::Cast, Arc::new(t))
            }
            A::ElementId(v) => self.bind_element_id(v)?,
            A::Let { definitions, value } => self.bind_let_expr(definitions, value, ctx)?,
        })
    }

    fn bind_aggregate(&mut self, a: &ast::Aggregate, ctx: &mut ExprCtx<'_>) -> Result<Expr, Error> {
        let allowed = |ctx: &ExprCtx<'_>| {
            if ctx.aggs.is_none() {
                return Err(rule("an aggregate function is not allowed here"));
            }
            if ctx.in_aggregate {
                return Err(rule("an aggregate function inside an aggregate function"));
            }
            Ok(())
        };
        if matches!(a, ast::Aggregate::CountAll) {
            allowed(ctx)?;
        }
        let outer = self.each.replace(Vec::new());
        let (kind, distinct, arg) = match a {
            ast::Aggregate::CountAll => (AggKind::CountStar, false, Expr::Lit(Value::Null)),
            ast::Aggregate::General {
                kind,
                quantifier,
                expr,
            } => {
                let k = match kind {
                    ast::GeneralSetFunction::Avg => AggKind::Avg,
                    ast::GeneralSetFunction::Count => AggKind::Count,
                    ast::GeneralSetFunction::Max => AggKind::Max,
                    ast::GeneralSetFunction::Min => AggKind::Min,
                    ast::GeneralSetFunction::Sum => AggKind::Sum,
                    ast::GeneralSetFunction::StddevSamp => AggKind::StddevSamp,
                    ast::GeneralSetFunction::StddevPop => AggKind::StddevPop,
                    ast::GeneralSetFunction::CollectList => {
                        gate("GF10")?;
                        AggKind::CollectList
                    }
                };
                (
                    k,
                    *quantifier == Some(ast::SetQuantifier::Distinct),
                    self.aggregate_argument(expr, ctx)?.fold(),
                )
            }
            ast::Aggregate::Binary {
                continuous,
                quantifier,
                dependent,
                independent,
            } => {
                gate("GF11")?;
                // One argument, the pair of both.
                let pair = vec![
                    self.aggregate_argument(dependent, ctx)?,
                    self.aggregate_argument(independent, ctx)?,
                ];
                (
                    if *continuous {
                        AggKind::PercentileCont
                    } else {
                        AggKind::PercentileDisc
                    },
                    *quantifier == Some(ast::SetQuantifier::Distinct),
                    Expr::Call(Func::List, pair),
                )
            }
        };
        // One that reads group variables folds their elements in each row
        // (GE09).
        let read = std::mem::replace(&mut self.each, outer).unwrap_or_default();
        if !read.is_empty() {
            gate("GE09")?;
            self.in_step(&read)?;
            return Ok(Expr::Each(read, Some((kind, distinct)), Box::new(arg)));
        }
        allowed(ctx)?;
        let slot = self.hidden(VarKind::Value, None);
        ctx.saw_aggregate = true;
        ctx.aggs
            .as_mut()
            .expect("checked above")
            .push((slot, kind, distinct, arg));
        Ok(Expr::Slot(slot))
    }

    /// An argument of an aggregate. It is evaluated on each row of the group,
    /// before any expression around the aggregate, so it may not read a
    /// variable of a `LET` that holds the aggregate.
    fn aggregate_argument(
        &mut self,
        e: &Spanned<ast::Expr>,
        ctx: &mut ExprCtx<'_>,
    ) -> Result<Expr, Error> {
        let inside = std::mem::replace(&mut ctx.in_aggregate, true);
        let scope = ctx
            .over
            .map(|s| std::mem::replace(&mut self.scope, s.to_vec()));
        let x = self.watching(|b| b.at(e.1, |b| b.bind_expr(&e.0, ctx)));
        if let Some(scope) = scope {
            self.scope = scope;
        }
        ctx.in_aggregate = inside;
        let (x, read) = x?;
        match read.iter().find(|s| self.lets.contains(s)) {
            None => Ok(x),
            Some(s) => Err(self.locate(
                rule(&format!(
                    "an aggregate reads '{}', a variable of the LET expression around it",
                    self.slots[*s].name
                )),
                e.1,
            )),
        }
    }

    /// `LET v = e, … IN x END` (GE03): the variables are visible in `x` only.
    /// They may not hide another one, as in the `LET` statement.
    //
    // Ported from zu @ a821319 crates/zu-query/src/binder.rs `bind_let_expr`
    // (Apache-2.0). Adapted: a definition does not see those before it.
    fn bind_let_expr(
        &mut self,
        definitions: &[Spanned<ast::LetVariableDef>],
        value: &Spanned<ast::Expr>,
        ctx: &mut ExprCtx<'_>,
    ) -> Result<Expr, Error> {
        gate("GE03")?;
        let mut new: Vec<(Box<str>, Slot)> = Vec::with_capacity(definitions.len());
        let mut defs = Vec::with_capacity(definitions.len());
        for Spanned(d, span) in definitions {
            let (name, slot, e) = self.at(*span, |b| b.let_definition(d, &new, ctx))?;
            new.push((name, slot));
            defs.push((slot, e));
        }
        let (visible, active) = (self.scope.len(), self.lets.len());
        self.lets.extend(new.iter().map(|(_, s)| *s));
        self.scope.append(&mut new);
        let x = self.at(value.1, |b| b.bind_expr(&value.0, ctx));
        self.scope.truncate(visible);
        self.lets.truncate(active);
        Ok(Expr::Let(defs, Box::new(x?)))
    }

    fn bind_exists(&mut self, x: &ast::Exists) -> Result<Expr, Error> {
        let (i, _) = self.subquery(|b| match x {
            ast::Exists::Pattern(p) => {
                let graph = b.graph_index(b.current_graph);
                b.tested = true;
                let pattern = b.at(p.1, |b| b.bind_graph_pattern(&p.0, graph))?;
                b.parts.push(Part::Match {
                    optional: false,
                    graph,
                    pattern,
                });
                Ok(())
            }
            // The statements are composed as in a linear query (GQ22).
            ast::Exists::Match(stmts) => {
                if stmts.len() > 1 {
                    gate("GQ22")?;
                }
                for Spanned(m, span) in stmts {
                    if stmts.len() == 1 && matches!(m, ast::MatchStatement::Optional(_)) {
                        return Err(b.locate(
                            rule("OPTIONAL MATCH as the only statement of EXISTS"),
                            *span,
                        ));
                    }
                    b.tested = true;
                    b.at(*span, |b| b.bind_match(m, false))?;
                }
                Ok(())
            }
            ast::Exists::Nested(p) => {
                b.tested = first_match_is_tested(&p.0);
                b.at(p.1, |b| b.bind_query_body(&p.0, "an EXISTS predicate"))
            }
        })?;
        Ok(Expr::Exists(i))
    }

    /// `VALUE { … }` (GQ18, rmp #198): a nested query bound as a subquery
    /// over the same frame, as `EXISTS { … }` is, so it reads the outer
    /// variables of the row it is evaluated on. Its result must be one
    /// column, and it must not write: a query specification holds only
    /// query statements (`GQL.g4` `nestedQuerySpecification`), so both are
    /// syntax rule violations (42000), as in zu @ `a821319`
    /// `crates/zu-query/src/binder.rs` `bind_value_query`.
    fn bind_value_query(&mut self, p: &ast::Procedure) -> Result<Expr, Error> {
        gate("GQ18")?;
        let (i, result) = self.subquery(|b| b.bind_query_body(p, "a value query expression"))?;
        match result.as_slice() {
            [(_, s)] => Ok(Expr::ValueQuery(i, *s)),
            _ => Err(rule(&format!(
                "a value query expression returns one column, not {}",
                result.len()
            ))),
        }
    }

    fn bind_case(&mut self, c: &ast::Case, ctx: &mut ExprCtx<'_>) -> Result<Expr, Error> {
        let null = || Box::new(Expr::Lit(Value::Null));
        Ok(match c {
            ast::Case::NullIf(a, b) => {
                let x = self.sub(a, ctx)?;
                Expr::NullIf(x, self.sub(b, ctx)?)
            }
            ast::Case::Coalesce(xs) => {
                let mut out = Vec::new();
                for x in xs {
                    out.push(*self.sub(x, ctx)?);
                }
                Expr::Coalesce(out)
            }
            ast::Case::Simple {
                operand,
                whens,
                else_result,
            } => {
                let op = self.sub(operand, ctx)?;
                let mut arms = Vec::new();
                for Spanned(w, span) in whens {
                    let mut tests = Vec::with_capacity(w.operands.len());
                    for Spanned(o, ospan) in &w.operands {
                        tests.push(self.at(*ospan, |b| b.when_operand(&op, o, ctx))?);
                    }
                    let r = self.at(*span, |b| b.bind_expr(&w.result.0, ctx))?;
                    arms.push((tests, r));
                }
                let e = match else_result {
                    Some(x) => self.sub(x, ctx)?,
                    None => null(),
                };
                Expr::Switch(op, arms, e)
            }
            ast::Case::Searched { whens, else_result } => {
                let mut arms = Vec::new();
                for (c, r) in whens {
                    let c = *self.sub(c, ctx)?;
                    self.boolean(&c, "WHEN")?;
                    arms.push((c, *self.sub(r, ctx)?));
                }
                let e = match else_result {
                    Some(x) => self.sub(x, ctx)?,
                    None => null(),
                };
                Expr::Case(arms, e)
            }
        })
    }

    fn when_operand(
        &mut self,
        operand: &Expr,
        o: &ast::WhenOperand,
        ctx: &mut ExprCtx<'_>,
    ) -> Result<When, Error> {
        Ok(match o {
            ast::WhenOperand::Value(v) => When::Cmp(CmpOp::Eq, *self.sub(v, ctx)?),
            ast::WhenOperand::Comparison { op: c, value } => {
                let c = match c {
                    ast::BinaryOp::Eq => CmpOp::Eq,
                    ast::BinaryOp::Ne => CmpOp::Ne,
                    ast::BinaryOp::Lt => CmpOp::Lt,
                    ast::BinaryOp::Gt => CmpOp::Gt,
                    ast::BinaryOp::Le => CmpOp::Le,
                    ast::BinaryOp::Ge => CmpOp::Ge,
                    _ => {
                        return Err(rule(
                            "a WHEN comparison with an operator that compares nothing",
                        ));
                    }
                };
                When::Cmp(c, *self.sub(value, ctx)?)
            }
            ast::WhenOperand::Null { not } => When::IsNull(*not),
            ast::WhenOperand::Normalized { not, form } => {
                When::IsNormalized(*not, form.unwrap_or(ast::NormalForm::Nfc))
            }
            ast::WhenOperand::ValueType {
                not, value_type, ..
            } => {
                gate("GA06")?;
                let t = self.at(value_type.1, |b| b.value_type(&value_type.0))?;
                When::IsTyped(*not, Arc::new(t))
            }
            ast::WhenOperand::Directed { not } => {
                gate("G110")?;
                When::Directed(*not)
            }
            ast::WhenOperand::Labeled { not, label } => {
                gate("G111")?;
                let test = self.label_test_of(operand, label)?;
                When::Labels(*not, test)
            }
            ast::WhenOperand::Source { not, edge } => {
                When::Endpoint(*not, true, self.endpoint_edge(edge)?)
            }
            ast::WhenOperand::Destination { not, edge } => {
                When::Endpoint(*not, false, self.endpoint_edge(edge)?)
            }
        })
    }

    /// A record constructor. A field given twice fails with 42000.
    fn record(
        &mut self,
        fields: &[Spanned<ast::Field>],
        ctx: &mut ExprCtx<'_>,
    ) -> Result<Expr, Error> {
        let mut names = BTreeSet::new();
        let mut out = Vec::with_capacity(fields.len());
        for Spanned(f, span) in fields {
            if !names.insert(&*f.name.0) {
                return Err(self.locate(
                    rule(&format!("the field '{}' is given twice", f.name.0)),
                    f.name.1,
                ));
            }
            let v = self.at(*span, |b| b.bind_expr(&f.value.0, ctx))?;
            out.push((Arc::from(&*f.name.0), v));
        }
        Ok(Expr::Record(out))
    }

    /// The argument of a temporal function: a record constructor is
    /// allowed there (`recordConstructor` inside GV39–GV41).
    fn temporal_arg(
        &mut self,
        e: &Spanned<ast::Expr>,
        ctx: &mut ExprCtx<'_>,
    ) -> Result<Expr, Error> {
        match &e.0 {
            ast::Expr::Literal(ast::Literal::Record(fields)) => self.record(fields, ctx),
            _ => Ok(*self.sub(e, ctx)?),
        }
    }

    fn bind_function(&mut self, f: &ast::Function, ctx: &mut ExprCtx<'_>) -> Result<Expr, Error> {
        use ast::Function as F;
        let math = |code, m| gate(code).map(|()| Func::Math(m));
        Ok(match f {
            F::Unary { kind, arg } => {
                let func = match kind {
                    ast::UnaryFunction::CharLength => Func::CharLength,
                    ast::UnaryFunction::Upper => Func::Upper,
                    ast::UnaryFunction::Lower => Func::Lower,
                    // Of a number (GF01) or of a duration (GV41).
                    ast::UnaryFunction::Abs => {
                        gate("GF01")?;
                        Func::Abs
                    }
                    ast::UnaryFunction::ByteLength => {
                        gate("GV35")?;
                        Func::ByteLength
                    }
                    ast::UnaryFunction::PathLength => {
                        gate("GF04")?;
                        Func::PathLength
                    }
                    ast::UnaryFunction::Elements => {
                        gate("GF04")?;
                        Func::Elements
                    }
                    ast::UnaryFunction::Cardinality => {
                        gate("GF12")?;
                        Func::Cardinality
                    }
                    ast::UnaryFunction::Size => {
                        gate("GF13")?;
                        Func::Size
                    }
                    ast::UnaryFunction::Sin => math("GF02", Math::Sin)?,
                    ast::UnaryFunction::Cos => math("GF02", Math::Cos)?,
                    ast::UnaryFunction::Tan => math("GF02", Math::Tan)?,
                    ast::UnaryFunction::Cot => math("GF02", Math::Cot)?,
                    ast::UnaryFunction::Sinh => math("GF02", Math::Sinh)?,
                    ast::UnaryFunction::Cosh => math("GF02", Math::Cosh)?,
                    ast::UnaryFunction::Tanh => math("GF02", Math::Tanh)?,
                    ast::UnaryFunction::Asin => math("GF02", Math::Asin)?,
                    ast::UnaryFunction::Acos => math("GF02", Math::Acos)?,
                    ast::UnaryFunction::Atan => math("GF02", Math::Atan)?,
                    ast::UnaryFunction::Degrees => math("GF02", Math::Degrees)?,
                    ast::UnaryFunction::Radians => math("GF02", Math::Radians)?,
                    ast::UnaryFunction::Log10 => math("GF03", Math::Log10)?,
                    ast::UnaryFunction::Ln => math("GF03", Math::Ln)?,
                    ast::UnaryFunction::Exp => math("GF03", Math::Exp)?,
                    ast::UnaryFunction::Sqrt => math("GF01", Math::Sqrt)?,
                    ast::UnaryFunction::Floor => math("GF01", Math::Floor)?,
                    ast::UnaryFunction::Ceiling => math("GF01", Math::Ceil)?,
                };
                Expr::Call(func, vec![*self.sub(arg, ctx)?])
            }
            F::Binary { kind, left, right } => {
                let func = match kind {
                    ast::BinaryFunction::Left => Func::Left,
                    ast::BinaryFunction::Right => Func::Right,
                    ast::BinaryFunction::Mod => math("GF01", Math::Mod)?,
                    ast::BinaryFunction::Power => math("GF01", Math::Power)?,
                    ast::BinaryFunction::Log => math("GF03", Math::Log)?,
                    ast::BinaryFunction::TrimList => {
                        gate("GV50")?;
                        Func::TrimList
                    }
                };
                Expr::Call(func, vec![*self.sub(left, ctx)?, *self.sub(right, ctx)?])
            }
            F::Trim {
                specification,
                characters,
                source,
            } => {
                let mut args = vec![*self.sub(source, ctx)?];
                if specification.is_none() && characters.is_none() {
                    return Ok(Expr::Call(Func::Trim, args));
                }
                gate("GF06")?;
                if let Some(c) = characters {
                    args.push(*self.sub(c, ctx)?);
                }
                let side = specification.unwrap_or(ast::TrimSpecification::Both);
                Expr::Call(Func::TrimOf(side, false), args)
            }
            F::MultiTrim {
                kind,
                source,
                characters,
            } => {
                gate("GF05")?;
                let mut args = vec![*self.sub(source, ctx)?];
                if let Some(c) = characters {
                    args.push(*self.sub(c, ctx)?);
                }
                Expr::Call(Func::TrimOf(*kind, true), args)
            }
            F::Normalize { source, form } => Expr::Call(
                Func::Normalize(form.unwrap_or(ast::NormalForm::Nfc)),
                vec![*self.sub(source, ctx)?],
            ),
            F::Datetime { kind, parameters } => {
                use ast::DatetimeFunction as D;
                let (code, now, of) = match kind {
                    D::CurrentDate => ("GV39", Func::CurrentDate, Func::Date),
                    D::Date => ("GV39", Func::CurrentDate, Func::Date),
                    D::CurrentTime => ("GV40", Func::CurrentTime, Func::ZonedTime),
                    D::ZonedTime => ("GV40", Func::CurrentTime, Func::ZonedTime),
                    D::LocalTime => ("GV39", Func::CurrentLocalTime, Func::LocalTime),
                    D::CurrentTimestamp => ("GV40", Func::CurrentTimestamp, Func::ZonedDatetime),
                    D::ZonedDatetime => ("GV40", Func::CurrentTimestamp, Func::ZonedDatetime),
                    D::LocalTimestamp => ("GV39", Func::CurrentLocalTimestamp, Func::LocalDatetime),
                    D::LocalDatetime => ("GV39", Func::CurrentLocalTimestamp, Func::LocalDatetime),
                };
                gate(code)?;
                match parameters {
                    None => Expr::Call(now, Vec::new()),
                    Some(p) => Expr::Call(of, vec![self.temporal_arg(p, ctx)?]),
                }
            }
            F::DurationBetween {
                left,
                right,
                year_to_month,
            } => {
                gate("GV41")?;
                let func = match year_to_month {
                    None => Func::DurationBetween,
                    Some(true) => Func::DurationBetweenMonths,
                    Some(false) => Func::DurationBetweenSeconds,
                };
                Expr::Call(func, vec![*self.sub(left, ctx)?, *self.sub(right, ctx)?])
            }
            F::Duration(x) => {
                gate("GV41")?;
                Expr::Call(Func::Duration, vec![self.temporal_arg(x, ctx)?])
            }
        })
    }

    /// The value of a literal, with its feature gates.
    pub(super) fn literal(&mut self, l: &ast::Literal) -> Result<Value, Error> {
        use ast::Literal as L;
        Ok(match l {
            L::Numeric(n) => literal_number(n)?,
            L::Boolean(t) => match t {
                ast::TruthValue::True => Value::Bool(true),
                ast::TruthValue::False => Value::Bool(false),
                ast::TruthValue::Unknown => Value::Null,
            },
            L::String(s) => {
                if s.no_escape {
                    gate("GL11")?;
                }
                Value::string(&s.value)
            }
            L::Bytes(digits) => {
                gate("GV35")?;
                Value::Bytes(byte_string(digits)?)
            }
            L::Temporal { kind, value } => {
                if value.0.no_escape {
                    gate("GL11")?;
                }
                temporal_literal(*kind, &value.0.value)?
            }
            L::Duration(value) => {
                gate("GV41")?;
                let s = &value.0.value;
                IsoDuration::parse(s).map(Value::from).ok_or_else(|| {
                    Error::new(codes::C22G0H, format!("invalid duration format: '{s}'"))
                })?
            }
            L::Interval {
                negative,
                value,
                qualifier,
            } => {
                gate("GL12")?;
                gate("GV41")?;
                let s = &value.0.value;
                interval::parse(s, qualifier, *negative)
                    .map(Value::from)
                    .map_err(|e| match e {
                        interval::Refused::Format => {
                            Error::new(codes::C22G0H, format!("invalid duration format: '{s}'"))
                        }
                        interval::Refused::Overflow => crate::query::functions::interval_overflow(),
                    })?
            }
            L::Null => Value::Null,
            // They hold expressions: `bind_expr` binds them.
            L::List { .. } | L::Record(_) => {
                return Err(crate::query::expr::internal("a constructor as a literal"));
            }
        })
    }

    /// A property key by name.
    pub(super) fn prop_key(&self, name: &str) -> Name {
        Name {
            name: name.into(),
            token: self.tx.engine().token_id(TokenKind::PropertyKey, name),
        }
    }

    /// A token reference of `kind` by name.
    pub(super) fn tok(&self, kind: TokenKind, name: &str) -> Tok {
        Tok {
            kind,
            name: Arc::from(name),
            token: self.tx.engine().token_id(kind, name),
        }
    }

    /// A label (`edge` false) or an edge type by name.
    pub(super) fn label(&self, name: &str, edge: bool) -> Name {
        let kind = if edge {
            TokenKind::EdgeType
        } else {
            TokenKind::Label
        };
        Name {
            name: name.into(),
            token: self.tx.engine().token_id(kind, name),
        }
    }

    /// A label expression over labels or edge types (G074 for `%`).
    pub(super) fn label_test(&self, e: &ast::LabelExpr, edge: bool) -> Result<LabelTest, Error> {
        Ok(match e {
            ast::LabelExpr::Label(n) => LabelTest::Label(self.tok(
                if edge {
                    TokenKind::EdgeType
                } else {
                    TokenKind::Label
                },
                n,
            )),
            ast::LabelExpr::Conjunction(a, b) => LabelTest::And(
                Box::new(self.label_test(&a.0, edge)?),
                Box::new(self.label_test(&b.0, edge)?),
            ),
            ast::LabelExpr::Disjunction(a, b) => LabelTest::Or(
                Box::new(self.label_test(&a.0, edge)?),
                Box::new(self.label_test(&b.0, edge)?),
            ),
            ast::LabelExpr::Negation(a) => LabelTest::Not(Box::new(self.label_test(&a.0, edge)?)),
            ast::LabelExpr::Parenthesized(a) => self.label_test(&a.0, edge)?,
            ast::LabelExpr::Wildcard => {
                gate("G074")?;
                LabelTest::Any
            }
        })
    }
}

/// The octets that the digits of a byte string literal state, without the
/// spaces between them; 42001 for digits that are not pairs of hexadecimal
/// digits.
fn byte_string(digits: &str) -> Result<Arc<[u8]>, Error> {
    let nibble = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    digits
        .as_bytes()
        .chunks(2)
        .map(|pair| match pair {
            [a, b] => Some(nibble(*a)? << 4 | nibble(*b)?),
            _ => None,
        })
        .collect::<Option<_>>()
        .ok_or_else(|| {
            Error::new(
                codes::C42001,
                "invalid syntax: a byte string literal holds pairs of hexadecimal digits",
            )
        })
}

/// The comparison `l op r`.
///
/// # Errors
///
/// 22G0U for two record constructors with different field names, which are
/// of closed record types that do not compare (gql-compat @ `9de1991`
/// `condition/22g0u/records-with-different-fields`). Two values whose types
/// are not known here compare by their fields when the statement runs.
fn compare(op: CmpOp, l: Box<Expr>, r: Box<Expr>) -> Result<Expr, Error> {
    fn names(e: &Expr) -> Option<BTreeSet<&str>> {
        match e {
            Expr::Record(fields) => Some(fields.iter().map(|(n, _)| &**n).collect()),
            _ => None,
        }
    }
    if let (Some(a), Some(b)) = (names(&l), names(&r))
        && a != b
    {
        return Err(Error::new(
            codes::C22G0U,
            "record fields do not match: two records with different fields are compared",
        ));
    }
    Ok(Expr::Cmp(op, l, r))
}

/// Whether `e` is a list by its form, that of a group variable's elements'
/// values aside.
fn is_list(e: &Expr) -> bool {
    match e {
        Expr::Call(Func::List | Func::TrimList | Func::Elements, _) | Expr::Lit(Value::List(_)) => {
            true
        }
        Expr::Concat(a, b) => is_list(a) || is_list(b),
        _ => false,
    }
}

/// The value of a numeric literal, with the gates of its form (GL01 to
/// GL10). An exact literal with a point, an exponent or `M` is a DECIMAL; the
/// suffix `F` gives a FLOAT32 and `D` a FLOAT64.
///
/// # Errors
///
/// 22003 for a number that its type does not hold.
fn literal_number(n: &ast::NumericLiteral) -> Result<Value, Error> {
    let t = &*n.text;
    let last = t.chars().last().unwrap_or(' ').to_ascii_lowercase();
    let sci = t.contains(['e', 'E']);
    let beyond = || literal_out_of_range(t);
    match n.kind {
        ast::NumericLiteralKind::Integer(radix) => unsigned(t, radix),
        ast::NumericLiteralKind::Exact => {
            gate(match (sci, last) {
                (true, _) => "GL06",
                (false, 'm') => "GL05",
                (false, _) => "GL04",
            })?;
            Decimal::parse(digits(t).trim_end_matches(['m', 'M']))
                .map(Value::from)
                .ok_or_else(beyond)
        }
        ast::NumericLiteralKind::Approximate => {
            if matches!(last, 'f' | 'd') {
                gate(if sci { "GL08" } else { "GL07" })?;
                gate(if last == 'f' { "GL09" } else { "GL10" })?;
            }
            let text = digits(t);
            let text = text.trim_end_matches(['f', 'F', 'd', 'D']);
            let f = if last == 'f' {
                text.parse::<f32>().ok().map(f64::from)
            } else {
                text.parse::<f64>().ok()
            };
            f.filter(|f| f.is_finite())
                .map(Value::Float)
                .ok_or_else(beyond)
        }
    }
}

/// The value of a temporal literal (GV39, GV40); 22007 for a string that
/// is not one.
fn temporal_literal(kind: ast::TemporalLiteralKind, s: &str) -> Result<Value, Error> {
    let v = match kind {
        ast::TemporalLiteralKind::Date => {
            temporal::parse(&Value::Date(jiff::civil::Date::constant(2000, 1, 1)), s)
        }
        ast::TemporalLiteralKind::Time => temporal::parse_time(s),
        ast::TemporalLiteralKind::Datetime | ast::TemporalLiteralKind::Timestamp => {
            temporal::parse_datetime(s)
        }
    };
    gate(match v {
        Some(Value::ZonedTime(_) | Value::ZonedDateTime(_)) => "GV40",
        _ => "GV39",
    })?;
    v.ok_or_else(|| {
        Error::new(
            codes::C22007,
            format!("invalid date, time, or datetime format: '{s}'"),
        )
    })
}

/// Whether how many matches the first pattern of the body `p` of an `EXISTS`
/// predicate has changes nothing: it is a `MATCH`, followed only by others and
/// by `FILTER`, and the result counts no rows, so no aggregate, `NEXT`,
/// `OFFSET` or `LIMIT`. False for a body that this does not know.
fn first_match_is_tested(p: &ast::Procedure) -> bool {
    use ast::SimpleQueryStatement::{Filter, Match};
    let ast::Statement::Query(ast::CompositeQueryExpr::Primary(q)) = &p.statement.0 else {
        return false;
    };
    let ast::LinearQueryStatement::Ambient(ast::AmbientLinearQueryStatement::Parts {
        statements,
        result:
            Spanned(
                ast::ResultStatement::Return {
                    statement,
                    order_by: None,
                },
                _,
            ),
    }) = &**q
    else {
        return false;
    };
    let plain = match &statement.0.items.0 {
        ast::ReturnItems::All | ast::ReturnItems::NoBindings => true,
        ast::ReturnItems::Items(xs) => (xs.iter())
            .all(|x| matches!(x.0.value.0, ast::Expr::Literal(_) | ast::Expr::Variable(_))),
    };
    plain
        && statement.0.group_by.is_none()
        && p.next_statements.is_empty()
        && p.binding_variable_defs.is_empty()
        && matches!(statements.first(), Some(Spanned(Match(_), _)))
        && (statements.iter()).all(|s| matches!(s.0, Match(_) | Filter(_)))
}
