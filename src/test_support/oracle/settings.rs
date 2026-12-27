//! Configuration equivalence (rmp #467): a statement has the same answer
//! whatever the plan, the memory, the transaction and the state of the
//! files. Every setting is judged against the reference evaluator, value by
//! value and bit by bit, not against another run of lpg: an answer with
//! more than one right form (a tie, the order of `COLLECT_LIST`, the last
//! bits of a float aggregate) is accepted by the same stated rule in each
//! ([`super::eval::Cell`]).

use tokio::runtime::Runtime;

use super::ast::{Clause, Expr};
use super::eval::{Fault, Graph};
use super::r#gen::{LABELS, PROPS, Statement, TYPES};
use super::run::{Lpg, Verdict, expected, judge, refused, writes, written};
use crate::api::{ConstraintKind, Database, Entity, IndexKind, TransactionOptions};
use crate::storage::sort::MIN_MEMORY;
use crate::tx::Isolation;

/// How a statement is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Setting {
    /// Again, with its plan in the cache.
    Warm,
    /// With every literal as a parameter.
    Parameters,
    /// With every parameter that has a literal form as a literal.
    Literals,
    /// Under snapshot isolation.
    Snapshot,
    /// In the transaction that inserted the graph, before its commit.
    Uncommitted,
    /// With the smallest memory quota of every operator.
    Spill,
}

pub(crate) const SETTINGS: [Setting; 6] = [
    Setting::Warm,
    Setting::Parameters,
    Setting::Literals,
    Setting::Snapshot,
    Setting::Uncommitted,
    Setting::Spill,
];

fn rewritten(s: &Statement, parameters: bool) -> Statement {
    let mut s = s.clone();
    for c in &mut s.query.clauses {
        for e in c.exprs_mut() {
            e.walk_mut(&mut |e| {
                if let Expr::Lit(_, p) = e {
                    *p = parameters;
                }
            });
        }
    }
    s
}

/// Runs `s` with `setting` and judges it.
pub(crate) fn check_with(
    rt: &Runtime,
    lpg: &mut Lpg,
    g: &Graph,
    s: &Statement,
    setting: Setting,
) -> Verdict {
    // First: a list literal joins the values of a group variable with `||`,
    // and a parameter does not (TS-20).
    let s = match setting {
        Setting::Parameters => &rewritten(s, true),
        Setting::Literals => &rewritten(s, false),
        _ => s,
    };
    let (want, after) = match expected(g, s) {
        Ok(want) => want,
        Err(Fault::Skip(why)) => return Verdict::Skipped(why),
        Err(e) => unreachable!("an error of a row outside its row: {e:?}"),
    };
    let options = TransactionOptions {
        isolation: if setting == Setting::Snapshot {
            Isolation::Snapshot
        } else {
            Isolation::Serializable
        },
        ..Default::default()
    };
    let core = lpg.db.engine_handle();
    let quota = |q| *core.core().spill_quota_override.lock().unwrap() = q;
    let tx = rt.block_on(lpg.session.begin(options)).unwrap();
    let inside = setting == Setting::Uncommitted;
    if inside {
        lpg.load(rt, g);
    }
    if setting == Setting::Spill {
        quota(Some(MIN_MEMORY));
    }
    let mut got = lpg.run(rt, &s.query);
    if setting == Setting::Warm && got.is_ok() && !writes(s) {
        got = lpg.run(rt, &s.query);
    }
    quota(None);
    let verdict = if let Some(v) = refused(s, || got.clone()) {
        v
    } else if writes(s) {
        written(rt, lpg, s, (&want, &after), &got)
    } else {
        judge(s, &want, &got)
    };
    rt.block_on(tx.rollback()).unwrap();
    if inside {
        rt.block_on(lpg.number());
    }
    verdict
}

/// Creates every kind of index on every label, edge type and property, and
/// the constraints that the generated graphs keep, and waits for them.
pub(crate) fn index_everything(rt: &Runtime, db: &Database, lpg: &Lpg) {
    const GRAPH: &str = "/public/lpg";
    rt.block_on(async {
        let s = &lpg.session;
        let mut built = Vec::new();
        for (entity, names) in [
            (Entity::Node, &LABELS[..]),
            (Entity::Relationship, &TYPES[..]),
        ] {
            built.push(
                s.create_index(GRAPH, IndexKind::Lookup, entity, "", &[])
                    .await,
            );
            for l in names {
                for (k, _, _) in PROPS {
                    let kind = IndexKind::SingleProperty;
                    built.push(s.create_index(GRAPH, kind, entity, l, &[k]).await);
                }
                built.push(
                    s.create_index(GRAPH, IndexKind::Range, entity, l, &["w", "i"])
                        .await,
                );
                let two = ["s", "f"];
                built.push(
                    s.create_index(GRAPH, IndexKind::Composite, entity, l, &two)
                        .await,
                );
                built.push(
                    s.create_index(GRAPH, IndexKind::Point, entity, l, &["pt"])
                        .await,
                );
                let unique = ConstraintKind::Unique;
                built.push(
                    s.create_constraint(GRAPH, unique, entity, l, &["uid"])
                        .await,
                );
            }
        }
        for id in built {
            db.engine_handle().wait_index(id.unwrap()).unwrap();
        }
    });
}

/// Whether `s` keeps the constraints of [`index_everything`].
pub(crate) fn keeps_constraints(s: &Statement) -> bool {
    !s.query.clauses.iter().any(|c| matches!(c, Clause::Set(_)))
        || !format!("{:?}", s.query).contains("\"uid\"")
}
