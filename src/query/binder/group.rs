//! Group variables (rmp #569): horizontal aggregation (GE09) and
//! element-wise operations (GQ17).
//!
//! A variable of a quantified path pattern is, outside it, the list of the
//! elements its iterations bound.
//!
//! * The argument of an aggregate that reads group variables stands for each
//!   of their elements, and the aggregate folds them in every row; it is not
//!   an aggregate of the rows, so it may stand in any value expression.
//! * A property of a group variable is the list of its elements' values, and
//!   arithmetic over such a list is done on each value.
//! * Several group variables in one expression are gone through in step, so
//!   they must be variables of the same iterations, bound in every one:
//!   42000 otherwise.
//! * A group variable, or a list of its elements' values, compared with one
//!   value is 22G13 (gql-compat @ `9de1991`
//!   `condition/22g13/group-variable-used-as-one-value`).
//
// The choice by what the argument reads follows zu @ a821319
// crates/zu-query/src/binder.rs `reads_a_group` and `bind_horizontal`
// (Apache-2.0), studied. Adapted: the argument is any expression.

use std::collections::BTreeSet;

use super::Binder;
use super::statements::rule;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::bound::{Degree, Ty, VarKind};
use crate::query::expr::{Expr, Slot};
use crate::query::features::gate;

/// What the binder knows of a group variable.
#[derive(Debug, Clone)]
pub(super) struct Group {
    /// The quantified path patterns whose iterations bind it: several when
    /// operands of a union declare it. By the first slot of each.
    of: BTreeSet<Slot>,
    /// Whether each iteration binds it.
    every: bool,
    /// Its elements.
    kind: VarKind,
    graph: Option<usize>,
    /// The slot of an element, once an expression needs it.
    pub(super) element: Option<Slot>,
}

impl Binder<'_> {
    /// Notes that `group` is the list of the variable `inner` of the
    /// quantified path pattern `of`.
    ///
    /// # Errors
    ///
    /// 42000 when it is the list of another kind of element in another
    /// operand of a union.
    pub(super) fn note_group(&mut self, group: Slot, inner: Slot, of: Slot) -> Result<(), Error> {
        let i = &self.slots[inner];
        let new = self.groups.get(&inner).cloned().unwrap_or(Group {
            of: BTreeSet::from([of]),
            every: i.degree == Degree::Singleton,
            kind: i.kind,
            graph: i.graph,
            element: None,
        });
        match self.groups.get_mut(&group) {
            None => {
                self.groups.insert(
                    group,
                    Group {
                        element: None,
                        ..new
                    },
                );
            }
            Some(g) if g.kind != new.kind => {
                return Err(rule(&format!(
                    "'{}' is bound to elements of two kinds",
                    self.slots[group].name
                )));
            }
            Some(g) => {
                g.of.extend(new.of);
                g.every &= new.every;
            }
        }
        Ok(())
    }

    /// The slot of an element of the group variable `s`, when an aggregate's
    /// argument is being bound; `None` for any other variable.
    pub(super) fn element_of(&mut self, s: Slot) -> Option<Slot> {
        self.each.as_ref()?;
        let element = self.element_slot(s)?;
        let read = self.each.as_mut()?;
        if !read.iter().any(|(e, _)| *e == element) {
            read.push((element, Expr::Slot(s)));
            // The order of the lists does not matter, and equal aggregates
            // must be equal expressions.
            read.sort_by_key(|(e, _)| *e);
        }
        Some(element)
    }

    /// The slot that holds one element of the group variable `s` at a time.
    fn element_slot(&mut self, s: Slot) -> Option<Slot> {
        let g = self.groups.get(&s)?;
        if g.element.is_some() {
            return g.element;
        }
        let e = self.hidden(g.kind, g.graph);
        self.groups.get_mut(&s)?.element = Some(e);
        Some(e)
    }

    /// `e`, or when it is a group variable, the expression over each of its
    /// elements.
    pub(super) fn of_each(&mut self, e: Box<Expr>) -> Result<Box<Expr>, Error> {
        let Expr::Slot(s) = *e else {
            return Ok(e);
        };
        let Some(element) = self.element_slot(s) else {
            return Ok(e);
        };
        gate("GQ17")?;
        Ok(Box::new(Expr::Each(
            vec![(element, *e)],
            None,
            Box::new(Expr::Slot(element)),
        )))
    }

    /// `f` of `parts`, done on each element when a part is a list of
    /// elements' values.
    ///
    /// # Errors
    ///
    /// 42000 for lists that are not gone through in step.
    pub(super) fn over_each<const N: usize>(
        &self,
        parts: [Box<Expr>; N],
        f: impl FnOnce([Box<Expr>; N]) -> Expr,
    ) -> Result<Expr, Error> {
        let mut all: Vec<(Slot, Expr)> = Vec::new();
        let mut listed = false;
        let parts = parts.map(|p| match *p {
            Expr::Each(defs, None, x) => {
                listed = true;
                for d in defs {
                    if !all.contains(&d) {
                        all.push(d);
                    }
                }
                x
            }
            p => Box::new(p),
        });
        if !listed {
            return Ok(f(parts));
        }
        all.sort_by_key(|(e, _)| *e);
        self.in_step(&all)?;
        Ok(Expr::Each(all, None, Box::new(f(parts))))
    }

    /// Fails unless the group variables of `defs` are lists of the same
    /// iterations.
    pub(super) fn in_step(&self, defs: &[(Slot, Expr)]) -> Result<(), Error> {
        let mut groups = defs.iter().filter_map(|(_, d)| match d {
            Expr::Slot(s) => self.groups.get(s),
            _ => None,
        });
        let Some(first) = groups.next() else {
            return Ok(());
        };
        let mut several = false;
        let mut same = true;
        for g in groups {
            several = true;
            same &= g.of == first.of && g.every;
        }
        if several && !(same && first.every) {
            return Err(rule(
                "the group variables of one expression must be bound together, by every iteration \
                 of one quantified path pattern",
            ));
        }
        Ok(())
    }

    /// Fails with 22G13 when a group variable, or a list of its elements'
    /// values, is compared with one value.
    pub(super) fn comparable(&self, l: &Expr, r: &Expr) -> Result<(), Error> {
        let group = |e: &Expr| match e {
            Expr::Slot(s) => self.groups.contains_key(s),
            Expr::Each(_, None, _) => true,
            _ => false,
        };
        let one = |e: &Expr| match e {
            Expr::Lit(v) => !matches!(v, crate::types::Value::List(_) | crate::types::Value::Null),
            Expr::Slot(s) => !group(e) && self.slots[*s].ty != Ty::Any,
            Expr::Each(_, Some((kind, _)), _) => {
                *kind != crate::query::aggregate::AggKind::CollectList
            }
            Expr::Prop(..)
            | Expr::Labels(..)
            | Expr::Not(_)
            | Expr::And(..)
            | Expr::Or(..)
            | Expr::Xor(..)
            | Expr::Cmp(..)
            | Expr::Arith(..)
            | Expr::Neg(_)
            | Expr::Pos(_)
            | Expr::IsNull(..)
            | Expr::IsTruth(..)
            | Expr::IsNormalized(..)
            | Expr::IsTyped(..)
            | Expr::Exists(_)
            | Expr::Record(_)
            | Expr::SessionUser => true,
            _ => false,
        };
        if group(l) && one(r) || group(r) && one(l) {
            return Err(Error::new(
                codes::C22G13,
                "invalid group variable value: a group variable is compared with one value",
            ));
        }
        Ok(())
    }
}
