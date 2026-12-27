//! Metamorphic oracles (rmp #467): relations between the answers of lpg to
//! different statements over one graph. They need no expected answer.
//!
//! The relations are published ones: ternary logic partitioning (Rigger and
//! Su, "Finding Bugs in Database Systems via Query Partitioning", OOPSLA
//! 2020), the non-optimizing reference engine (Rigger and Su, "Detecting
//! Optimization Bugs in Database Engines via Non-Optimizing Reference
//! Engine Construction", ESEC/FSE 2020), pivoted query synthesis (Rigger
//! and Su, OSDI 2020), differential query execution (Song and others, ICSE
//! 2023) and equivalent expression transformation (Jiang and Su, OSDI
//! 2024). SQLancer @ `a513c87` (`src/sqlancer/common/oracle/`) and GDBMeter
//! @ `1a743f7` (both MIT) were studied for their use on SQL and on graphs.
//!
//! Every oracle works on one shape of statement, which the shrinker keeps:
//! `MATCH …`, `FILTER p`, `RETURN` of the variables.

use std::collections::BTreeMap;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;
use tokio::runtime::Runtime;

use super::ast::{Agg, Clause, Cmp, Expr, Page, Query, Return, Select, SetItem, SetOp, Truth};
use super::eval::{Cell, Env, Fault, Graph, Reference};
use super::r#gen::{Gen, Statement};
use super::path::Rules;
use super::path_eval::group_variables;
use super::run::{Lpg, Rows, UNFINISHED, Verdict, class_of, refused, unfinished};
use super::value::{group, total};
use crate::types::Value;

/// The oracles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Relation {
    /// The rows where `p` is TRUE, FALSE and UNKNOWN are all the rows.
    TlpWhere,
    /// The same for the distinct rows.
    TlpDistinct,
    /// The same for `COUNT`, `MIN` and `MAX` of each part.
    TlpAggregate,
    /// The same for the groups of a key.
    TlpGroup,
    /// `p` as a filter keeps as many rows as `p` as a value is TRUE for.
    NoRec,
    /// A row of the match is found again by a predicate that is TRUE for it.
    Pqs,
    /// `MATCH`, `SET` and `DELETE` with one predicate affect the same nodes.
    Dqe,
    /// An equivalent form of `p` keeps the same rows.
    Eet,
    /// `UNION ALL` of the three parts is all the rows (rmp #594).
    TlpUnion,
    /// All the rows `EXCEPT ALL` and `INTERSECT ALL` those where `p` is TRUE
    /// are the other rows and those.
    SetSplit,
    /// A statement inside `CALL { … }` has the rows that it has alone.
    Called,
    /// A simplified path pattern has the rows of the full one that it stands
    /// for.
    Simplified,
}

pub(crate) const RELATIONS: [Relation; 12] = [
    Relation::TlpWhere,
    Relation::TlpDistinct,
    Relation::TlpAggregate,
    Relation::TlpGroup,
    Relation::NoRec,
    Relation::Pqs,
    Relation::Dqe,
    Relation::Eet,
    Relation::TlpUnion,
    Relation::SetSplit,
    Relation::Called,
    Relation::Simplified,
];

/// The statement that carries a pattern, a predicate and the variables.
pub(crate) fn subject(rng: &mut ChaCha8Rng) -> Statement {
    loop {
        let (pattern, p, scope) = Gen::pattern_and_predicate(rng);
        let Clause::Match { rules, paths, .. } = &pattern else {
            unreachable!()
        };
        // Which paths these return is open, so two runs may differ.
        let open = paths.iter().any(|p| {
            matches!(
                rules.prefix(p).select,
                Some(Select::Any(_) | Select::AnyShortest | Select::Shortest(_))
            )
        });
        if open || scope.is_empty() {
            continue;
        }
        let items = scope
            .iter()
            .enumerate()
            .map(|(i, (v, _))| (Expr::Var(v.clone()), format!("c{i}")))
            .collect();
        return Statement {
            query: Query {
                clauses: vec![pattern, Clause::Filter(p), result(items)],
            },
            risky: false,
        };
    }
}

fn result(items: Vec<(Expr, String)>) -> Clause {
    Clause::Return(Return {
        distinct: false,
        items,
        group: None,
        having: None,
        select: false,
        page: Page::default(),
    })
}

fn not(p: &Expr) -> Expr {
    Expr::Not(Box::new(p.clone()))
}

fn is(p: &Expr, t: Truth) -> Expr {
    Expr::IsTruth(Box::new(p.clone()), false, t)
}

/// `p` partitioned: TRUE, FALSE and UNKNOWN.
fn parts(p: &Expr) -> [Expr; 3] {
    [p.clone(), not(p), is(p, Truth::Unknown)]
}

/// The forms of `p` that have its value in three-valued logic, or, for the
/// last two, at least where it is TRUE.
fn equivalents(p: &Expr) -> Vec<Expr> {
    let b = |e: &Expr| Box::new(e.clone());
    let truth = |t| Expr::Lit(Value::Bool(t), false);
    let mut out = vec![
        not(&not(p)),
        Expr::And(b(p), Box::new(truth(true))),
        Expr::Or(Box::new(truth(false)), b(p)),
        Expr::Or(b(p), b(p)),
        not(&Expr::Or(Box::new(not(p)), Box::new(truth(false)))),
        Expr::Coalesce(vec![p.clone(), p.clone()]),
        Expr::Case(vec![(p.clone(), truth(true)), (not(p), truth(false))], None),
        Expr::Case(vec![(truth(false), not(p))], Some(b(p))),
        is(p, Truth::True),
        Expr::Coalesce(vec![p.clone(), truth(false)]),
    ];
    // Each operand of a comparison in another form, and the comparison
    // turned round.
    out.extend(match p {
        Expr::Cmp(op, x, y) => {
            let turned = match op {
                Cmp::Lt => Cmp::Gt,
                Cmp::Le => Cmp::Ge,
                Cmp::Gt => Cmp::Lt,
                Cmp::Ge => Cmp::Le,
                same => *same,
            };
            let null = Expr::Lit(Value::Null, false);
            let mut forms = vec![
                Expr::Cmp(turned, y.clone(), x.clone()),
                Expr::Cmp(
                    *op,
                    Box::new(Expr::Coalesce(vec![(**x).clone(), null])),
                    y.clone(),
                ),
                Expr::Cmp(
                    *op,
                    x.clone(),
                    Box::new(Expr::Case(vec![(truth(true), (**y).clone())], None)),
                ),
            ];
            forms.extend(match op {
                Cmp::Eq => Some(not(&Expr::Cmp(Cmp::Ne, x.clone(), y.clone()))),
                Cmp::Ne => Some(not(&Expr::Cmp(Cmp::Eq, x.clone(), y.clone()))),
                _ => None,
            });
            forms
        }
        Expr::And(x, y) => vec![
            not(&Expr::Or(Box::new(not(x)), Box::new(not(y)))),
            Expr::And(y.clone(), x.clone()),
        ],
        Expr::Or(x, y) => vec![
            not(&Expr::And(Box::new(not(x)), Box::new(not(y)))),
            Expr::Or(y.clone(), x.clone()),
        ],
        _ => vec![],
    });
    out
}

/// Each row as text, sorted: equal lists are the same rows.
fn bag(rows: &Rows) -> Vec<String> {
    let mut out: Vec<String> = rows.iter().map(|r| format!("{r:?}")).collect();
    out.sort();
    out
}

fn wrong(class: &str, text: String) -> Verdict {
    Verdict::Wrong(class.to_owned(), text)
}

/// One statement's parts and the session that runs its variants.
struct Case<'a> {
    rt: &'a Runtime,
    lpg: &'a Lpg,
    pattern: &'a Clause,
    p: &'a Expr,
    items: &'a [(Expr, String)],
}

/// The rows of a statement, or the verdict that it failed.
type Got = Result<Rows, Verdict>;

impl Case<'_> {
    fn run(&self, clauses: Vec<Clause>) -> Got {
        let q = Query { clauses };
        self.lpg.run(self.rt, &q).map_err(|e| {
            if e.code == UNFINISHED {
                return unfinished(&e);
            }
            wrong(
                &format!("error {}", class_of(&e.text)),
                format!("{}\n  in: {q:?}", e.text),
            )
        })
    }

    /// `MATCH … WHERE p RETURN items`.
    fn filtered(&self, p: &Expr, items: Vec<(Expr, String)>, distinct: bool) -> Got {
        let Clause::Match {
            optional,
            rules,
            paths,
            ..
        } = self.pattern
        else {
            unreachable!()
        };
        let mut r = result(items);
        if let Clause::Return(r) = &mut r {
            r.distinct = distinct;
        }
        self.run(vec![
            Clause::Match {
                optional: *optional,
                rules: rules.clone(),
                paths: paths.clone(),
                cond: Some(p.clone()),
            },
            r,
        ])
    }

    /// `MATCH … [FILTER p] RETURN` of the variables.
    fn body(&self, p: Option<Expr>) -> Vec<Clause> {
        let mut out = vec![self.pattern.clone()];
        out.extend(p.map(Clause::Filter));
        out.push(result(self.items.to_vec()));
        out
    }

    fn all(&self, items: Vec<(Expr, String)>, distinct: bool) -> Got {
        let mut r = result(items);
        if let Clause::Return(r) = &mut r {
            r.distinct = distinct;
        }
        self.run(vec![self.pattern.clone(), r])
    }

    fn check(&self, relation: Relation, g: &Graph, pick: usize) -> Result<Verdict, Verdict> {
        let items = self.items.to_vec();
        let differ = |what: &str, a: &Rows, b: &Rows| {
            let (a, b) = (bag(a), bag(b));
            if a == b {
                Verdict::Rows
            } else {
                wrong(
                    what,
                    format!("{relation:?}: {what}\n  one:   {a:?}\n  other: {b:?}"),
                )
            }
        };
        match relation {
            Relation::TlpWhere => {
                let mut split = Rows::new();
                for p in parts(self.p) {
                    split.extend(self.filtered(&p, items.clone(), false)?);
                }
                Ok(differ(
                    "the parts are not the rows",
                    &self.all(items, false)?,
                    &split,
                ))
            }
            Relation::TlpDistinct => {
                let mut split = Rows::new();
                for p in parts(self.p) {
                    split.extend(self.filtered(&p, items.clone(), true)?);
                }
                let all = self.all(items, true)?;
                let (mut a, mut b) = (bag(&all), bag(&split));
                let n = a.len();
                a.dedup();
                b.dedup();
                Ok(if n != a.len() {
                    wrong(
                        "DISTINCT repeats",
                        format!("DISTINCT repeats a row: {all:?}"),
                    )
                } else if a != b {
                    wrong(
                        "the distinct parts are not the distinct rows",
                        format!("{a:?}\n{b:?}"),
                    )
                } else {
                    Verdict::Rows
                })
            }
            Relation::TlpAggregate => {
                let of = Box::new(self.scalar(pick));
                let agg = |k| Expr::Agg(k, false, of.clone());
                let items: Vec<(Expr, String)> = [Agg::Count, Agg::Min, Agg::Max]
                    .into_iter()
                    .enumerate()
                    .map(|(i, k)| (agg(k), format!("a{i}")))
                    .collect();
                let all = self.all(items.clone(), false)?.remove(0);
                let (mut count, mut least, mut most) = (0, Value::Null, Value::Null);
                for p in parts(self.p) {
                    let r = self.filtered(&p, items.clone(), false)?.remove(0);
                    let Value::Int(n) = r[0] else { unreachable!() };
                    count += n;
                    let null = |v: &Value| matches!(v, Value::Null);
                    if !null(&r[1]) && (null(&least) || total(&r[1], &least).is_lt()) {
                        least = r[1].clone();
                    }
                    if !null(&r[2]) && (null(&most) || total(&r[2], &most).is_gt()) {
                        most = r[2].clone();
                    }
                }
                let same = |x: &Value, y: &Value| group(x) == group(y) && total(x, y).is_eq();
                let ok = matches!(all[0], Value::Int(n) if n == count)
                    && same(&all[1], &least)
                    && same(&all[2], &most);
                Ok(if ok {
                    Verdict::Rows
                } else {
                    let text = format!("{all:?}\n  parts: {:?}", [Value::Int(count), least, most]);
                    wrong("the aggregates of the parts differ", text)
                })
            }
            Relation::TlpGroup => {
                let star = Expr::Agg(
                    Agg::CountStar,
                    false,
                    Box::new(Expr::Lit(Value::Null, false)),
                );
                let (key, name) = items[pick % items.len()].clone();
                let items = vec![(key, name), (star, "n".to_owned())];
                let count = |rows: Rows, into: &mut BTreeMap<String, i64>| {
                    for r in rows {
                        let Value::Int(n) = r[1] else { unreachable!() };
                        *into.entry(format!("{:?}", r[0])).or_default() += n;
                    }
                };
                let (mut all, mut split) = (BTreeMap::new(), BTreeMap::new());
                count(self.all(items.clone(), false)?, &mut all);
                for p in parts(self.p) {
                    count(self.filtered(&p, items.clone(), false)?, &mut split);
                }
                Ok(if all == split {
                    Verdict::Rows
                } else {
                    wrong(
                        "the groups of the parts differ",
                        format!("{all:?}\n  parts: {split:?}"),
                    )
                })
            }
            Relation::NoRec => {
                let kept = self.filtered(self.p, items, false)?.len();
                let value = is(self.p, Truth::True);
                let values = self.all(vec![(value, "t".to_owned())], false)?;
                let held = values
                    .iter()
                    .filter(|r| matches!(r[0], Value::Bool(true)))
                    .count();
                Ok(if kept == held {
                    Verdict::Rows
                } else {
                    let text = format!("{kept} rows kept, but {held} where the predicate is TRUE");
                    wrong("a filter and a value differ", text)
                })
            }
            Relation::Pqs => {
                // The pivot comes from the graph, not from lpg, so that a
                // row that lpg never finds is a pivot too.
                let every = Query {
                    clauses: vec![self.pattern.clone(), result(items.clone())],
                };
                let rows = match Reference::new(g.clone()).run(&every) {
                    Ok(a) if !a.faults.is_empty() => {
                        return Err(wrong("the pattern fails", format!("{:?}", a.faults)));
                    }
                    Ok(a) => a.rows,
                    Err(Fault::Skip(why)) => return Ok(Verdict::Skipped(why)),
                    Err(e) => return Err(wrong("the pattern fails", format!("{e:?}"))),
                };
                if rows.is_empty() {
                    return Ok(Verdict::Skipped("no row"));
                }
                let pivot: Option<Vec<Value>> = rows[pick % rows.len()]
                    .iter()
                    .map(|c| match c {
                        Cell::Exact(v) => Some(v.clone()),
                        _ => None,
                    })
                    .collect();
                let Some(pivot) = pivot else {
                    return Ok(Verdict::Skipped("an open pivot"));
                };
                let mut env = Env::new();
                for ((e, _), v) in self.items.iter().zip(&pivot) {
                    if let Expr::Var(name) = e {
                        env.insert(name.clone(), v.clone());
                    }
                }
                let p = match Reference::new(g.clone()).expr(self.p, &env) {
                    Ok(Value::Bool(true)) => self.p.clone(),
                    Ok(Value::Bool(false)) => not(self.p),
                    Ok(Value::Null) => is(self.p, Truth::Unknown),
                    Err(Fault::Skip(why)) => return Ok(Verdict::Skipped(why)),
                    other => {
                        return Err(wrong(
                            "a predicate is not a truth value",
                            format!("{other:?}"),
                        ));
                    }
                };
                let found = self.filtered(&p, items, false)?;
                Ok(if bag(&found).contains(&format!("{pivot:?}")) {
                    Verdict::Rows
                } else {
                    wrong(
                        "the pivot row is lost",
                        format!("{pivot:?} is not in {found:?}\n  by {p:?}"),
                    )
                })
            }
            Relation::Dqe => self.affected(g),
            Relation::Eet => {
                let want = self.filtered(self.p, items.clone(), false)?;
                let forms = equivalents(self.p);
                let form = &forms[pick % forms.len()];
                let differs =
                    |got: &Rows| match differ("an equivalent predicate differs", &want, got) {
                        Verdict::Wrong(c, t) => Err(wrong(&c, format!("{t}\n  form: {form:?}"))),
                        _ => Ok(()),
                    };
                differs(&self.filtered(form, items.clone(), false)?)?;
                // The same predicate as a statement of its own, and as a
                // variable.
                let r = result(items);
                let name = "truth".to_owned();
                differs(&self.run(vec![
                    self.pattern.clone(),
                    Clause::Filter(form.clone()),
                    r.clone(),
                ])?)?;
                differs(&self.run(vec![
                    self.pattern.clone(),
                    Clause::Let(vec![(name.clone(), form.clone())]),
                    Clause::Filter(Expr::Var(name)),
                    r,
                ])?)?;
                Ok(Verdict::Rows)
            }
            Relation::TlpUnion => {
                let mut clauses = Vec::new();
                for p in parts(self.p) {
                    if !clauses.is_empty() {
                        clauses.push(Clause::Op(SetOp::Union(true)));
                    }
                    clauses.extend(self.body(Some(p)));
                }
                let split = self.run(clauses)?;
                Ok(differ(
                    "the union of the parts is not the rows",
                    &self.all(items, false)?,
                    &split,
                ))
            }
            Relation::SetSplit => {
                let [yes, no, unknown] = parts(self.p);
                let combined = |op| {
                    let mut clauses = self.body(None);
                    clauses.push(Clause::Op(op));
                    clauses.extend(self.body(Some(yes.clone())));
                    self.run(clauses)
                };
                let kept = combined(SetOp::Intersect(true))?;
                let want = self.filtered(&yes, items.clone(), false)?;
                let v = differ("INTERSECT ALL is not the part", &want, &kept);
                if !matches!(v, Verdict::Rows) {
                    return Ok(v);
                }
                let left = combined(SetOp::Except(true))?;
                let mut want = self.filtered(&no, items.clone(), false)?;
                want.extend(self.filtered(&unknown, items, false)?);
                Ok(differ("EXCEPT ALL is not the other parts", &want, &left))
            }
            Relation::Called => {
                let want = self.run(self.body(Some(self.p.clone())))?;
                let names = (items.iter())
                    .map(|(_, n)| (Expr::Var(n.clone()), n.clone()))
                    .collect();
                let got = self.run(vec![
                    Clause::Call {
                        optional: false,
                        scope: Some(vec![]),
                        body: Box::new(Query {
                            clauses: self.body(Some(self.p.clone())),
                        }),
                    },
                    result(names),
                ])?;
                Ok(differ("a called statement differs", &want, &got))
            }
            Relation::Simplified => {
                let mut full = self.pattern.clone();
                let Clause::Match { paths, .. } = &mut full else {
                    unreachable!()
                };
                let mut changed = false;
                for rich in paths.iter_mut().filter_map(|p| p.rich.as_mut()) {
                    let to = rich.1.full();
                    changed |= to != rich.1;
                    rich.1 = to;
                }
                if !changed {
                    return Ok(Verdict::Skipped("no simplified pattern"));
                }
                let got = self.run(vec![full, result(items.clone())])?;
                Ok(differ(
                    "a simplified pattern differs from the full one",
                    &self.all(items, false)?,
                    &got,
                ))
            }
        }
    }

    /// Whether `v` holds one node or edge of a match. An aggregate of a
    /// group variable is horizontal, and `SET` refuses one.
    fn is_element(&self, v: &str) -> bool {
        let Clause::Match { paths, .. } = self.pattern else {
            unreachable!()
        };
        (v.starts_with('n') || v.starts_with('e')) && !group_variables(paths).iter().any(|g| g == v)
    }

    /// A property of the first element, else the variable itself.
    fn scalar(&self, pick: usize) -> Expr {
        let props = ["uid", "s", "d", "i", "f", "t"];
        let e = &self.items[pick % self.items.len()].0;
        match e {
            Expr::Var(v) if self.is_element(v) => {
                Expr::Prop(Box::new(e.clone()), props[pick % props.len()].to_owned())
            }
            _ => Expr::Lit(Value::Int(1), false),
        }
    }

    fn affected(&self, g: &Graph) -> Result<Verdict, Verdict> {
        let node = self.items.iter().find_map(|(e, _)| match e {
            Expr::Var(v) if v.starts_with('n') && self.is_element(v) => Some(v.clone()),
            _ => None,
        });
        let Some(v) = node else {
            return Ok(Verdict::Skipped("no node variable"));
        };
        let mut read = self.filtered(self.p, vec![(Expr::Var(v.clone()), "n".to_owned())], true)?;
        read.retain(|r| !matches!(r[0], Value::Null));
        let want = bag(&read);
        let every = || Clause::Match {
            optional: false,
            rules: Rules::default(),
            paths: vec![super::ast::Path {
                var: None,
                select: None,
                start: super::ast::Element {
                    var: Some("x".to_owned()),
                    ..Default::default()
                },
                steps: vec![],
                rich: None,
            }],
            cond: None,
        };
        let x = || vec![(Expr::Var("x".to_owned()), "x".to_owned())];
        let begin = || {
            self.rt
                .block_on(self.lpg.session.begin(Default::default()))
                .unwrap()
        };
        let mark = "mark".to_owned();
        let tx = begin();
        let set = self.run(vec![
            self.pattern.clone(),
            Clause::Filter(self.p.clone()),
            Clause::Set(vec![SetItem::Prop(
                v.clone(),
                mark.clone(),
                Expr::Lit(Value::Int(1), false),
            )]),
        ]);
        let marked = self.run(vec![
            every(),
            Clause::Filter(Expr::IsNull(
                Box::new(Expr::Prop(Box::new(Expr::Var("x".to_owned())), mark)),
                true,
            )),
            result(x()),
        ]);
        self.rt.block_on(tx.rollback()).unwrap();
        set?;
        let marked = bag(&marked?);
        if marked != want {
            return Ok(wrong(
                "SET and MATCH differ",
                format!("SET {marked:?}\n  MATCH {want:?}"),
            ));
        }
        let tx = begin();
        let gone = self.run(vec![
            self.pattern.clone(),
            Clause::Filter(self.p.clone()),
            Clause::Delete(true, vec![Expr::Var(v)]),
        ]);
        let left = self.run(vec![every(), result(x())]);
        self.rt.block_on(tx.rollback()).unwrap();
        gone?;
        let left = bag(&left?);
        let kept: Rows = g.nodes.keys().map(|id| vec![Value::Node(*id)]).collect();
        let deleted: Vec<String> = bag(&kept)
            .into_iter()
            .filter(|r| !left.contains(r))
            .collect();
        Ok(if deleted == want {
            Verdict::Rows
        } else {
            wrong(
                "DELETE and MATCH differ",
                format!("DELETE {deleted:?}\n  MATCH {want:?}"),
            )
        })
    }
}

/// Judges `relation` on a [`subject`]; `pick` chooses the row, the form or
/// the key it looks at.
pub(crate) fn holds(
    rt: &Runtime,
    lpg: &Lpg,
    g: &Graph,
    s: &Statement,
    relation: Relation,
    pick: usize,
) -> Verdict {
    let [
        pattern @ Clause::Match { cond: None, .. },
        Clause::Filter(p),
        Clause::Return(r),
    ] = s.query.clauses.as_slice()
    else {
        return Verdict::Skipped("another shape");
    };
    let variables = r.items.iter().all(|(e, _)| matches!(e, Expr::Var(_)));
    if !variables || r.items.is_empty() || r.distinct || r.page != Page::default() {
        return Verdict::Skipped("another shape");
    }
    // The evaluator gives up on a statement that is too large, also for lpg.
    match Reference::new(g.clone()).run(&s.query) {
        Err(Fault::Skip(why)) => return Verdict::Skipped(why),
        // The relations are between the rows of statements that do not fail.
        Ok(answer) if !answer.faults.is_empty() => {
            return Verdict::Skipped("a predicate that fails");
        }
        _ => {}
    }
    // Every variant keeps the pattern, so GQL refuses it too.
    if let Some(v) = refused(s, || lpg.run(rt, &s.query)) {
        return v;
    }
    let case = Case {
        rt,
        lpg,
        pattern,
        p,
        items: &r.items,
    };
    match case.check(relation, g, pick) {
        Ok(v) | Err(v) => v,
    }
}

/// A row, form or key to look at.
pub(crate) fn pick(rng: &mut ChaCha8Rng) -> usize {
    rng.random_range(0..10_000)
}
