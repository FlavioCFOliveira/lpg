use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use rand::RngExt;
use tokio::runtime::Runtime;

use crate::obs::names::store_size::SPILL_BYTES;
use crate::obs::recording::RecordingSink;
use crate::test_support::algo::AllowAll;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::test_support::random::TestContext;

use super::ast::{
    Clause, Cmp, Dialect, Expr, Fun, NewEnd, Op, Page, Query, Return, SetOp, Sort, print,
};
use super::eval::Graph;
use super::r#gen::{Gen, Statement, graph};
use super::laws::{broken, values};
use super::path_eval::{Refusal, refusals};
use super::relations::{RELATIONS, holds, pick, subject};
use super::run::{
    Failure, Lpg, Outcome, SLOW, Verdict, check, describe, expected, judge, rows_after_matches,
};
use super::settings::{SETTINGS, Setting, check_with, index_everything, keeps_constraints};
use super::shrink::shrink;
use super::tally::{self, Tally};
use super::value::{call, component};
use crate::types::{IsoDuration, Value};

/// The shrunk form of a failing statement.
pub(super) fn report(
    rt: &Runtime,
    lpg: &mut Lpg,
    g: Graph,
    s: Statement,
    class: &str,
    judge: &mut dyn FnMut(&Runtime, &mut Lpg, &Graph, &Statement) -> Verdict,
) -> String {
    let mut loaded = g.clone();
    let (g, s) = shrink(g, s, 6_000, &mut |g, s| {
        if *g != loaded {
            lpg.load(rt, g);
            loaded = g.clone();
        }
        matches!(judge(rt, lpg, g, s), Verdict::Wrong(c, _) if c == class)
    });
    lpg.load(rt, &g);
    let Verdict::Wrong(_, why) = judge(rt, lpg, &g, &s) else {
        panic!("the shrunk statement no longer fails: {}", describe(&g, &s));
    };
    format!("{why}\n{}", describe(&g, &s))
}

/// The rounds of an oracle: about `n`, or 50 times as many in the nightly
/// profile.
pub(super) fn rounds(ctx: &mut TestContext, n: usize) -> usize {
    let n = if ctx.config.nightly { 50 * n } else { n };
    ctx.at_least(n)
}

/// `LPG_ORACLE_KEEP=n`: go on after a difference, up to `n`, and print all.
fn keep_going() -> usize {
    std::env::var("LPG_ORACLE_KEEP").map_or(1, |n| n.parse().unwrap())
}

/// The graphs after which an oracle changes to a new database: a test's
/// storage keeps its log and its unsynced writes in memory, and `/tmp` may
/// be memory too, so what a test holds must not grow with its rounds.
pub(super) const GRAPHS_OF_ONE_DATABASE: usize = 50;

/// The statements after which the oracle of spilled statements does.
const STATEMENTS_OF_ONE_DATABASE: usize = 50;

/// Closes the database of `lpg`, runs the check on close and removes it.
pub(super) fn finish(ctx: &mut TestContext, rt: &Runtime, lpg: Lpg) {
    let mut lpg = lpg;
    lpg.hang_up(rt);
    let Lpg { db, session, .. } = lpg;
    drop(session);
    let location = db.inner.location.clone();
    rt.block_on(db.close()).unwrap();
    drop(db);
    ctx.check_on_close_of(&location).unwrap();
}

/// [`finish`], and a new, empty database.
pub(super) fn renewed(ctx: &mut TestContext, rt: &Runtime, lpg: Lpg) -> Lpg {
    finish(ctx, rt, lpg);
    let db = rt.block_on(ctx.new_database());
    Lpg::new(rt, db, &Graph::default())
}

/// Compares lpg with the reference evaluator on `graphs` graphs, with the
/// statements of `draw`, or four reads for each write, and returns how often
/// each verdict came.
fn against_reference(
    ctx: &mut TestContext,
    graphs: usize,
    statements: usize,
    draw: Option<Draw>,
) -> BTreeMap<String, usize> {
    let draw = |rng: &mut _, i| match draw {
        Some(draw) => draw(rng),
        None if i % 5 == 4 => Gen::write(rng),
        None => Gen::read(rng),
    };
    against(
        ctx,
        graphs,
        statements,
        &graph,
        &draw,
        &|_, lpg, _| lpg,
        &check,
    )
}

/// How a generator draws a statement.
type Draw = fn(&mut rand::rngs::ChaCha8Rng) -> Statement;

/// What a new database is reached through.
pub(super) type Through<'a> = &'a dyn Fn(&Runtime, Lpg, &mut rand::rngs::ChaCha8Rng) -> Lpg;

/// Compares lpg with what `check` says of `statements` statements of `draw`
/// on each of `graphs` graphs of `model`.
#[allow(clippy::type_complexity)]
pub(super) fn against(
    ctx: &mut TestContext,
    graphs: usize,
    statements: usize,
    model: &dyn Fn(&mut rand::rngs::ChaCha8Rng) -> Graph,
    draw: &dyn Fn(&mut rand::rngs::ChaCha8Rng, usize) -> Statement,
    through: Through<'_>,
    check: &dyn Fn(&Runtime, &Lpg, &Graph, &Statement) -> Verdict,
) -> BTreeMap<String, usize> {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let rt = ctx.runtime();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut tally = Tally::default();
    let mut wrong = Vec::new();
    let db = rt.block_on(ctx.new_database());
    let mut lpg = through(&rt, Lpg::new(&rt, db, &Graph::default()), ctx.rng());
    'graphs: for n in 0..graphs {
        if n > 0 && n % GRAPHS_OF_ONE_DATABASE == 0 {
            lpg = through(&rt, renewed(ctx, &rt, lpg), ctx.rng());
        }
        let g = model(ctx.rng());
        lpg.load(&rt, &g);
        for i in 0..statements {
            let s = draw(ctx.rng(), i);
            print(&s.query, Dialect::Gql).unwrap();
            let v = check(&rt, &lpg, &g, &s);
            let key = match &v {
                Verdict::Skipped(why) => format!("skipped: {why}"),
                Verdict::Wrong(c, _) => format!("wrong: {c}"),
                v => format!("{v:?}"),
            };
            *counts.entry(key).or_default() += 1;
            if let Verdict::Wrong(class, text) = &v
                && class == SLOW
            {
                // Each smaller statement would take the 20 s again.
                tally.add(&s, [&Verdict::Skipped(SLOW)]);
                let rows = rows_after_matches(&g, &s);
                let text = format!("{text}\n  {rows}\n{}", describe(&g, &s));
                println!("--- {}: {text}", wrong.len() + 1);
                wrong.push(text);
                continue;
            }
            tally.add(&s, [&v]);
            if let Verdict::Wrong(class, why) = v {
                // What the shrinking may lose: a difference that only the
                // state of this database gives.
                println!(
                    "drawn: graph {n}, statement {i}: {class}: {why}\n{}",
                    describe(&g, &s)
                );
                wrong.push(report(
                    &rt,
                    &mut lpg,
                    g.clone(),
                    s,
                    &class,
                    &mut |rt, lpg, g, s| check(rt, lpg, g, s),
                ));
                println!("--- {}: {}", wrong.len(), wrong.last().unwrap());
                if wrong.len() >= keep_going() {
                    break 'graphs;
                }
                lpg.load(&rt, &g);
            }
        }
    }
    println!("{counts:#?}");
    tally.finish();
    finish(ctx, &rt, lpg);
    assert!(
        wrong.is_empty(),
        "{} differences; the first: {}",
        wrong.len(),
        wrong[0]
    );
    counts
}

lpg_test! {
    /// lpg returns what the reference evaluator returns, and leaves the
    /// graph it leaves (rmp #467).
    fn the_answers_are_those_of_the_reference(ctx) {
        let graphs = rounds(ctx, 6);
        against_reference(ctx, graphs, 40, None);
    }
}

lpg_test! {
    /// A statement fails only on a row that its result needs, and gives the
    /// rows before that one first (rmp #523, #524).
    fn a_failing_row_fails_only_what_needs_it(ctx) {
        let graphs = rounds(ctx, 4);
        let counts = against_reference(ctx, graphs, 60, Some(Gen::failing));
        for verdict in ["Rows", "Failed"] {
            assert!(counts.contains_key(verdict), "no statement is judged {verdict}: {counts:?}");
        }
    }
}

// Through Bolt the answers, the rows before an error and the stored graphs
// are the same: every kind of operation has a random check there too (rmp
// #524).
#[cfg(feature = "bolt")]
lpg_test! {
    fn the_answers_through_bolt_are_those_of_the_reference(ctx) {
        // A statement that takes too long would lose the connection.
        fn draw(rng: &mut rand::rngs::ChaCha8Rng) -> Statement {
            loop {
                let s = any(rng);
                if s.query.longest_path() <= 3 && !s.query.numeric() {
                    return s;
                }
            }
        }
        let graphs = rounds(ctx, 6);
        // Bolt has no decimals (`bolt::value`).
        let model = |rng: &mut _| graph(rng).without("n");
        let through = |rt: &Runtime, lpg: Lpg, rng: &mut _| lpg.over_bolt(rt, rng);
        let counts = against(ctx, graphs, 40, &model, &|rng, _| draw(rng), &through, &check);
        for verdict in ["Rows", "Failed"] {
            assert!(counts.contains_key(verdict), "no statement is judged {verdict}: {counts:?}");
        }
    }
}

/// The statement of `FOR x IN [1, 1, 0, 1] …`, whose third row divides by 0.
fn third_row_fails(filter: bool, page: Page) -> Statement {
    let int = |i| Expr::Lit(Value::Int(i), false);
    let x = || Expr::Var("x".to_owned());
    let quotient = || Expr::Arith(Op::Div, Box::new(int(1)), Box::new(x()));
    let mut clauses = vec![Clause::For(
        "x".to_owned(),
        Expr::List([1, 1, 0, 1].map(int).to_vec()),
        None,
    )];
    if filter {
        clauses.push(Clause::Filter(Expr::Cmp(
            Cmp::Eq,
            Box::new(quotient()),
            Box::new(int(1)),
        )));
    }
    clauses.push(Clause::Return(Return {
        distinct: false,
        items: vec![(if filter { x() } else { quotient() }, "y".to_owned())],
        group: None,
        having: None,
        select: false,
        page,
    }));
    Statement {
        query: Query { clauses },
        risky: true,
    }
}

/// The oracle reports each form of the defect of rmp #523, which its earlier
/// rules excused, and accepts the right answers.
#[test]
fn the_oracle_reports_an_error_on_a_row_that_is_not_needed() {
    let rows = |n: usize| vec![vec![Value::Int(1)]; n];
    let fails = |n: usize, code: &str| {
        Err(Failure {
            code: code.to_owned(),
            text: "division by zero".to_owned(),
            before: rows(n),
        })
    };
    let page = |offset, limit| Page {
        keys: vec![],
        offset,
        limit,
    };
    let verdict = |filter: bool, p: Page, got: Outcome| {
        let s = third_row_fails(filter, p);
        let (want, _) = expected(&Graph::default(), &s).unwrap();
        judge(&s, &want, &got)
    };
    for filter in [false, true] {
        // Right: the rows before the failing one, and an error only where
        // the page holds it.
        assert_eq!(
            verdict(filter, page(None, Some(2)), Ok(rows(2))),
            Verdict::Rows
        );
        for p in [page(None, None), page(None, Some(3))] {
            assert_eq!(verdict(filter, p, fails(2, "22012")), Verdict::Failed);
        }
        // Wrong: each is a defect that the oracle accepted before.
        for (p, got, class) in [
            (page(None, Some(2)), fails(0, "22012"), "a needless error"),
            (page(None, Some(2)), fails(2, "22012"), "a needless error"),
            (page(None, Some(0)), fails(0, "22012"), "a needless error"),
            (page(None, None), fails(0, "22012"), "rows before the error"),
            (page(None, None), fails(1, "22012"), "rows before the error"),
            (page(None, None), fails(2, "22003"), "another error"),
            (page(None, None), Ok(rows(3)), "no error"),
            (page(None, Some(3)), Ok(rows(3)), "no error"),
            (page(None, Some(2)), Ok(rows(1)), "rows"),
        ] {
            let v = verdict(filter, p.clone(), got);
            let is = matches!(&v, Verdict::Wrong(c, _) if c.starts_with(class));
            assert!(is, "{class} with {p:?}: {v:?}");
        }
    }
    // A projected value that fails outside the page is not needed, a filter
    // that fails on a row that the page counts is, and a sort needs all.
    let after = || page(Some(3), None);
    let v = verdict(false, after(), fails(0, "22012"));
    assert!(matches!(&v, Verdict::Wrong(c, _) if c.starts_with("a needless error")));
    assert_eq!(verdict(false, after(), Ok(rows(1))), Verdict::Rows);
    assert_eq!(verdict(true, after(), fails(0, "22012")), Verdict::Failed);
    let sorted = || Page {
        keys: vec![Sort::var("y", false)],
        ..page(None, Some(1))
    };
    assert_eq!(verdict(false, sorted(), fails(0, "22012")), Verdict::Failed);
    for (got, class) in [
        (Ok(rows(1)), "no error"),
        (fails(1, "22012"), "rows before the error"),
    ] {
        let v = verdict(false, sorted(), got);
        assert!(
            matches!(&v, Verdict::Wrong(c, _) if c.starts_with(class)),
            "{v:?}"
        );
    }
}

/// Each rule that accepts an error or fewer rows still reports a lost row, a
/// lost error and another error (rmp #524): a row before an `OFFSET`, a write
/// below a `LIMIT`, a sort that does not read the failing value, and
/// `DISTINCT` after a write.
#[test]
fn no_rule_of_the_oracle_hides_a_lost_row() {
    let int = |i| Expr::Lit(Value::Int(i), false);
    let x = || Expr::Var("x".to_owned());
    let quotient = || Expr::Arith(Op::Div, Box::new(int(1)), Box::new(x()));
    // `FOR x IN [1, 1, 0, 1] <between> RETURN <items> <page>`.
    let statement = |between: Option<Clause>, distinct, items: Vec<Expr>, page| {
        let list = Expr::List([1, 1, 0, 1].map(int).to_vec());
        let mut clauses = vec![Clause::For("x".to_owned(), list, None)];
        clauses.extend(between);
        let names = ["y", "z"].map(str::to_owned);
        clauses.push(Clause::Return(Return {
            distinct,
            items: items.into_iter().zip(names).collect(),
            group: None,
            having: None,
            select: false,
            page,
        }));
        Statement {
            query: Query { clauses },
            risky: true,
        }
    };
    let page = |offset, limit| Page {
        keys: vec![],
        offset,
        limit,
    };
    let by_y = |limit| Page {
        keys: vec![Sort::var("y", true)],
        ..page(None, limit)
    };
    let insert = |fields| {
        Some(Clause::Insert(
            NewEnd::New(vec!["A".to_owned()], fields),
            None,
        ))
    };
    let failing = || vec![("i".to_owned(), quotient())];
    let define = || Some(Clause::Let(vec![("w".to_owned(), quotient())]));
    let one = || vec![quotient()];
    let two = || vec![x(), quotient()];
    // A statement, its number of columns, the rows that it gives, and
    // whether an error follows them.
    let cases = [
        (
            statement(define(), false, vec![x()], page(Some(3), None)),
            1,
            0,
            true,
        ),
        (
            statement(None, false, one(), page(Some(3), None)),
            1,
            1,
            false,
        ),
        (
            statement(insert(failing()), false, vec![x()], page(None, Some(0))),
            1,
            0,
            true,
        ),
        (
            statement(insert(vec![]), false, one(), page(None, Some(0))),
            1,
            0,
            false,
        ),
        (
            statement(insert(vec![]), false, one(), page(None, Some(2))),
            1,
            2,
            false,
        ),
        (statement(None, false, two(), by_y(None)), 2, 3, true),
        (statement(None, false, two(), by_y(Some(3))), 2, 3, false),
        (
            statement(None, true, one(), page(None, Some(1))),
            1,
            1,
            false,
        ),
        (
            statement(insert(vec![]), true, one(), page(None, Some(1))),
            1,
            1,
            true,
        ),
    ];
    for (s, columns, n, fails) in cases {
        let (want, _) = expected(&Graph::default(), &s).unwrap();
        let outcome = |n: usize, code: Option<&str>| {
            let rows = vec![vec![Value::Int(1); columns]; n];
            match code {
                None => Ok(rows),
                Some(code) => Err(Failure {
                    code: code.to_owned(),
                    text: String::new(),
                    before: rows,
                }),
            }
        };
        let text = &s.query;
        let code = fails.then_some("22012");
        let right = if fails {
            Verdict::Failed
        } else {
            Verdict::Rows
        };
        assert_eq!(judge(&s, &want, &outcome(n, code)), right, "{text:?}");
        let mut wrong = vec![
            // A row too many, an error lost or too much, another error.
            outcome(n + 1, code),
            outcome(n, (!fails).then_some("22012")),
            outcome(n, Some("22003")),
        ];
        // Each row lost.
        wrong.extend((0..n).map(|n| outcome(n, code)));
        for got in wrong {
            let v = judge(&s, &want, &got);
            assert!(matches!(v, Verdict::Wrong(..)), "{text:?}: {got:?}: {v:?}");
        }
    }
}

/// Judges a statement for one kind of check, by its number, with one draw of
/// its own.
type Judge<'a> = &'a dyn Fn(&Runtime, &mut Lpg, &Graph, &Statement, usize, usize) -> Verdict;

/// Runs `judge` on `statements` statements of each of `graphs` graphs, and
/// panics with every difference, shrunk.
fn over_graphs(
    ctx: &mut TestContext,
    graphs: usize,
    statements: usize,
    draw: &dyn Fn(&mut rand::rngs::ChaCha8Rng, &Graph) -> Statement,
    kinds: usize,
    prepare: &dyn Fn(&Runtime, &Lpg),
    judge: Judge<'_>,
) {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let rt = ctx.runtime();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut tally = Tally::default();
    let mut wrong = Vec::new();
    let db = rt.block_on(ctx.new_database());
    let mut lpg = Lpg::new(&rt, db, &Graph::default());
    prepare(&rt, &lpg);
    'graphs: for n in 0..graphs {
        if n > 0 && n % GRAPHS_OF_ONE_DATABASE == 0 {
            lpg = renewed(ctx, &rt, lpg);
            prepare(&rt, &lpg);
        }
        let g = graph(ctx.rng());
        lpg.load(&rt, &g);
        for _ in 0..statements {
            let s = draw(ctx.rng(), &g);
            let pick = pick(ctx.rng());
            let mut verdicts = Vec::new();
            for kind in 0..kinds {
                let v = judge(&rt, &mut lpg, &g, &s, kind, pick);
                let key = match &v {
                    Verdict::Skipped(why) => format!("{kind} skipped: {why}"),
                    Verdict::Wrong(c, _) => format!("{kind} wrong: {c}"),
                    v => format!("{kind} {v:?}"),
                };
                *counts.entry(key).or_default() += 1;
                verdicts.push(v.clone());
                if let Verdict::Wrong(class, _) = v {
                    println!("drawn: {}", print(&s.query, Dialect::Gql).unwrap().0);
                    let judge =
                        &mut |rt: &_, lpg: &mut _, g: &_, s: &_| judge(rt, lpg, g, s, kind, pick);
                    wrong.push(report(&rt, &mut lpg, g.clone(), s.clone(), &class, judge));
                    println!("--- {kind}: {}", wrong.last().unwrap());
                    if wrong.len() >= keep_going() {
                        break 'graphs;
                    }
                    lpg.load(&rt, &g);
                }
            }
            tally.add(&s, &verdicts);
        }
    }
    println!("{counts:#?}");
    tally.finish();
    finish(ctx, &rt, lpg);
    assert!(
        wrong.is_empty(),
        "{} differences; the first: {}",
        wrong.len(),
        wrong[0]
    );
}

lpg_test! {
    /// The answers of lpg keep every relation of [`RELATIONS`] (rmp #467).
    fn the_answers_keep_the_metamorphic_relations(ctx) {
        let graphs = rounds(ctx, 4);
        over_graphs(ctx, graphs, 12, &|rng, _| subject(rng), RELATIONS.len(), &|_, _| {}, &|rt, lpg, g, s, k, pick| {
            holds(rt, lpg, g, s, RELATIONS[k], pick)
        });
    }
}

/// A read, or two times in ten a write and one time a statement with failing
/// rows.
fn any(rng: &mut rand::rngs::ChaCha8Rng) -> Statement {
    match rng.random_range(0..10) {
        0 | 1 => Gen::write(rng),
        2 => Gen::failing(rng),
        _ => Gen::read(rng),
    }
}

lpg_test! {
    /// A statement has its answer in every setting of [`SETTINGS`] (rmp
    /// #467).
    fn every_setting_gives_the_answer(ctx) {
        let graphs = rounds(ctx, 4);
        over_graphs(ctx, graphs, 12, &|rng, _| any(rng), SETTINGS.len(), &|_, _| {}, &|rt, lpg, g, s, k, _| {
            check_with(rt, lpg, g, s, SETTINGS[k])
        });
    }
}

lpg_test! {
    /// The same with every kind of index and a uniqueness constraint.
    fn every_setting_gives_the_answer_with_indexes(ctx) {
        let graphs = rounds(ctx, 3);
        let index = |rt: &Runtime, lpg: &Lpg| index_everything(rt, &lpg.db, lpg);
        over_graphs(ctx, graphs, 12, &|rng, _| any(rng), SETTINGS.len(), &index, &|rt, lpg, g, s, k, _| {
            if keeps_constraints(s) {
                check_with(rt, lpg, g, s, SETTINGS[k])
            } else {
                Verdict::Skipped("a constraint")
            }
        });
    }
}

lpg_test! {
    /// A graph and its answers survive a checkpoint, a reopening, and a
    /// backup and its restore (rmp #467).
    fn the_answers_survive_the_files(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        let rt = ctx.runtime();
        for round in 0..rounds(ctx, 1) {
            let g = graph(ctx.rng());
            let statements: Vec<Statement> = (0..25).map(|_| any(ctx.rng())).collect();
            let mut db = rt.block_on(ctx.new_database());
            let mut lpg = Lpg::new(&rt, db.clone(), &g);
            let target = ctx.temp_dir().join(format!("oracle-backup-{round}"));
            for step in ["loaded", "checkpointed", "reopened", "restored"] {
                match step {
                    "checkpointed" => {
                        db.engine_handle().checkpoint().unwrap();
                    }
                    "reopened" | "restored" => {
                        let location = db.inner.location.clone();
                        if step == "restored" {
                            std::fs::create_dir(&target).unwrap();
                            rt.block_on(db.backup(&target)).unwrap();
                        }
                        drop(lpg);
                        rt.block_on(db.close()).unwrap();
                        db = if step == "restored" {
                            ctx.check_on_close_of(&location).unwrap();
                            rt.block_on(ctx.restore_database(&target))
                        } else {
                            rt.block_on(ctx.open_database(&location))
                        };
                        lpg = Lpg::attach(&rt, db.clone());
                    }
                    _ => {}
                }
                for s in &statements {
                    if let Verdict::Wrong(_, why) = check(&rt, &lpg, &g, s) {
                        panic!("{step}: {why}\n{}", describe(&g, s));
                    }
                }
            }
            drop(db);
            finish(ctx, &rt, lpg);
            std::fs::remove_dir_all(&target).unwrap();
        }
    }
}

/// The reference computes with durations as Neo4j 2026.09.0 answered when
/// it was asked (rmp #468).
#[test]
fn the_reference_knows_the_durations_of_neo4j() {
    let duration = |s, n| Value::from(IsoDuration::new(0, 0, s, n).unwrap());
    let parts = [
        "seconds",
        "minutes",
        "hours",
        "minutesOfHour",
        "secondsOfMinute",
        "nanosecondsOfSecond",
    ];
    for (d, want) in [
        (duration(-1, 500_000_000), [-1, 0, 0, 0, -1, 500_000_000]),
        (
            duration(-3601, 999_999_999),
            [-3601, -60, -1, 0, -1, 999_999_999],
        ),
        (duration(-61, 1), [-61, -1, 0, -1, -1, 1]),
    ] {
        for (name, want) in parts.into_iter().zip(want) {
            assert_eq!(component(&d, name), Ok(Value::Int(want)), "{d:?}.{name}");
        }
    }
    let at = |s: &str| Value::LocalDateTime(s.parse().unwrap());
    for (a, b, want) in [
        (
            "1969-12-31T23:59:59.25",
            "2024-03-01T12:30:15.25",
            (649, 29, 45_016, 0),
        ),
        (
            "2024-01-16T12:30:15.25",
            "1970-01-31T23:59:59.5",
            (-647, -15, -45_016, 250_000_000),
        ),
        (
            "2023-08-15T18:15:26.999999999",
            "2025-03-28T01:00:00",
            (19, 12, 24_273, 1),
        ),
    ] {
        let (m, d, s, n) = want;
        let want = IsoDuration::new(m, d, s, n).unwrap();
        let got = call(Fun::Between, &[at(a), at(b)]);
        assert_eq!(got, Ok(want.into()), "from {a} to {b}");
    }
}

lpg_test! {
    /// Equality, order, distinctness and index keys agree for every pair of
    /// generated values, and with the reference (rmp #467).
    fn values_keep_the_laws(ctx) {
        let n = ctx.at_least(150);
        let mut all = values(ctx.rng(), n);
        for a in &all {
            for b in &all {
                if let Some(law) = broken(a, b) {
                    panic!("{law}");
                }
            }
        }
        // Transitive: sorted, every pair is in order.
        all.sort_by(crate::types::total_cmp);
        for (i, a) in all.iter().enumerate() {
            for b in &all[i..] {
                assert!(crate::types::total_cmp(a, b).is_le(), "{a:?} after {b:?}");
            }
        }
    }
}

lpg_test! {
    /// A search by an indexed value has its answer in every setting (rmp
    /// #467).
    fn every_setting_gives_the_answer_of_a_seek(ctx) {
        let graphs = rounds(ctx, 6);
        let index = |rt: &Runtime, lpg: &Lpg| index_everything(rt, &lpg.db, lpg);
        over_graphs(ctx, graphs, 12, &Gen::seek, SETTINGS.len(), &index, &|rt, lpg, g, s, k, _| {
            check_with(rt, lpg, g, s, SETTINGS[k])
        });
    }
}

/// The names of [`super::ast::Query::features`] for every construct of the
/// generator.
const CONSTRUCTS: &[&str] = &[
    "ALL SHORTEST",
    "ALL paths",
    "AND",
    "ANY SHORTEST",
    "ANY k",
    "COALESCE",
    "DELETE VALUE",
    "DELETE",
    "DETACH DELETE",
    "DISTINCT",
    "EXISTS",
    "FILTER",
    "FOR",
    "GA03",
    "GA05",
    "GA06",
    "GE03",
    "GP02",
    "GP03",
    "GP05",
    "GQ02",
    "operand in braces",
    "GQ03 ALL",
    "GQ03 DISTINCT",
    "GQ04",
    "GQ05",
    "GQ06",
    "GQ07",
    "GQ11",
    "GQ14",
    "GQ15",
    "GQ16",
    "GQ17",
    "GQ17 ||",
    "GQ19",
    "GQ21",
    "GQ22",
    "GQ24",
    "GV01",
    "GV02",
    "GV03",
    "GV04",
    "GV06",
    "GV07",
    "GV09",
    "GV11",
    "GV12",
    "GV13",
    "GV14",
    "GV15",
    "GV16",
    "GV17",
    "GV20",
    "GV21",
    "GV24",
    "GV30",
    "GV45",
    "GV50 maximum",
    "GV50",
    "GV55",
    "GV65",
    "GV66",
    "GV90",
    "HAVING",
    "INSERT",
    "IS False",
    "IS NORMALIZED",
    "IS NULL",
    "IS True",
    "IS Unknown",
    "LET",
    "LIMIT",
    "MATCH",
    "NEXT YIELD",
    "NEXT",
    "NOT",
    "NULLIF",
    "OFFSET",
    "OPTIONAL CALL",
    "OPTIONAL MATCH",
    "OR",
    "ORDER BY DESC",
    "ORDER BY statement",
    "ORDER BY",
    "PATH",
    "REMOVE",
    "RETURN",
    "SELECT",
    "SET",
    "SHORTEST k GROUPS",
    "SHORTEST k",
    "VALUE",
    "WHERE",
    "aggregate Avg DISTINCT",
    "aggregate Avg",
    "aggregate Collect DISTINCT",
    "aggregate Collect",
    "aggregate Count DISTINCT",
    "aggregate Count",
    "aggregate CountStar",
    "aggregate Max DISTINCT",
    "aggregate Max",
    "aggregate Min DISTINCT",
    "aggregate Min",
    "aggregate StddevPop DISTINCT",
    "aggregate StddevPop",
    "aggregate StddevSamp DISTINCT",
    "aggregate StddevSamp",
    "aggregate Sum DISTINCT",
    "aggregate Sum",
    "arithmetic Add",
    "arithmetic Div",
    "arithmetic Mul",
    "arithmetic Sub",
    "bounded edge",
    "compare Eq",
    "compare Ge",
    "compare Gt",
    "compare Le",
    "compare Lt",
    "compare Ne",
    "component",
    "concatenation",
    "edge any direction",
    "edge left or right",
    "edge left",
    "edge right",
    "element WHERE",
    "element properties",
    "function AbsDuration",
    "function Between",
    "function BetweenMonths",
    "function BetweenSeconds",
    "function Cardinality",
    "function PathCardinality",
    "function Fields",
    "function Rows",
    "function CharLength",
    "function Elements",
    "function Left",
    "function Lower",
    "function Normalize",
    "function PathLength",
    "function Right",
    "function Size",
    "function Trim",
    "function TrimList",
    "function Upper",
    "grouping",
    "label AND",
    "label NOT",
    "label OR",
    "label",
    "list",
    "literal",
    "parameter",
    "path variable",
    "property",
    "quantified path",
    "record",
    "searched CASE",
    "several path patterns",
    "simple CASE",
    "unary minus",
    "unbounded edge",
    "unbounded path",
    "variable",
];

/// Every operator of `op_name` (`src/query/plan/mod.rs`) but `CatalogStatements`
/// and `ProcedureCall`: the generator writes neither catalog statements nor
/// procedure calls.
const OPERATORS: &[&str] = &[
    "AllNodesScan",
    "Apply",
    "Argument",
    "Create",
    "Delete",
    "DetachDelete",
    "Distinct",
    "EagerAggregation",
    "EmptyResult",
    "ExhaustiveLimit",
    "Expand(All)",
    "Expand(Into)",
    "Filter",
    "Limit",
    "NodeByLabelScan",
    "NodeIndexSeek",
    "NodeIndexSeekByRange",
    "Optional",
    "PathSelection",
    "ProduceResults",
    "Projection",
    "RemoveLabels",
    "RemoveProperty",
    "Repeat(Trail)",
    "SetLabels",
    "SetProperties",
    "SetProperty",
    "ShortestPath",
    "Skip",
    "Sort",
    "Top",
    "Unwind",
];

lpg_test! {
    /// The generator draws every construct it has, and its statements reach
    /// every operator of [`OPERATORS`] (rmp #467).
    fn every_construct_and_operator_is_drawn(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        let rt = ctx.runtime();
        let db = rt.block_on(ctx.new_database());
        let mut lpg = Lpg::new(&rt, db, &Graph::default());
        index_everything(&rt, &lpg.db, &lpg);
        let missing = |all: &[&str], seen: &BTreeMap<String, usize>| -> Vec<String> {
            let all = all.iter().filter(|x| !seen.contains_key(**x));
            all.map(|x| (*x).to_owned()).collect()
        };
        let mut constructs: BTreeMap<String, usize> = BTreeMap::new();
        let mut operators: BTreeMap<String, usize> = BTreeMap::new();
        for n in 0..15_000 {
            // The planner may use no index at all on one graph.
            if n % 250 == 0 {
                let all_seen = missing(CONSTRUCTS, &constructs).is_empty()
                    && missing(OPERATORS, &operators).is_empty();
                if n >= 1_500 && all_seen {
                    break;
                }
                lpg.load(&rt, &graph(ctx.rng()));
            }
            let s = any(ctx.rng());
            for f in s.query.features() {
                *constructs.entry(f).or_default() += 1;
            }
            let (text, params) = print(&s.query, Dialect::Gql).unwrap();
            let plan = rt.block_on(lpg.session.explain(&text, params));
            let mut plans = match plan {
                Ok(plan) => vec![plan],
                Err(e) => {
                    let why = refusals(&s.query);
                    assert!(why.iter().any(|r| r.is_in(&e.to_string())), "{e}\n{text}");
                    continue;
                }
            };
            while let Some(p) = plans.pop() {
                *operators.entry(p.name.clone()).or_default() += 1;
                plans.extend(p.children.iter().cloned());
            }
        }
        println!("{constructs:#?}{operators:#?}");
        assert_eq!(missing(CONSTRUCTS, &constructs), Vec::<String>::new());
        assert_eq!(missing(OPERATORS, &operators), Vec::<String>::new());
        finish(ctx, &rt, lpg);
    }
}

/// Ten constructs that have an operator of their own, each by one of its
/// names in [`Query::features`].
pub(super) const COMBINED: [&[&str]; 10] = [
    &[
        "GQ02",
        "GQ03 ALL",
        "GQ03 DISTINCT",
        "GQ04",
        "GQ05",
        "GQ06",
        "GQ07",
    ],
    &["GP02", "GP03"],
    &["GQ21", "OPTIONAL MATCH", "OPTIONAL CALL"],
    &["G030", "G032"],
    &["G037"],
    &["G035", "quantified path"],
    &[
        "ALL SHORTEST",
        "ANY SHORTEST",
        "ANY k",
        "SHORTEST k",
        "SHORTEST k GROUPS",
    ],
    &["EXISTS", "VALUE"],
    &["GQ15", "grouping"],
    &["ORDER BY"],
];

/// The optional features that no generated statement has, and why (rmp
/// #594).
const LEFT_OUT: &[(&[&str], &str)] = &[
    (
        &[
            "GA08", "GC01", "GC02", "GC03", "GC04", "GC05", "GG01", "GG02", "GG03", "GG04", "GG05",
            "GG20", "GG21", "GG22", "GG23", "GG24", "GG25", "GG26", "GP16", "GP18", "GS01", "GS02",
            "GS03", "GS04", "GS05", "GS06", "GS07", "GS08", "GS10", "GS11", "GS12", "GS13", "GS14",
            "GS15", "GS16", "GT01", "GT02", "GT03",
        ],
        "not a query: the catalog, a session, a transaction or a status object",
    ),
    (
        &[
            "GB01", "GB02", "GB03", "GL01", "GL02", "GL03", "GL04", "GL05", "GL06", "GL07", "GL08",
            "GL09", "GL10", "GL11", "GL12",
        ],
        "a lexical form, which changes no plan",
    ),
    (
        &[
            "GV05", "GV08", "GV10", "GV18", "GV19", "GV22", "GV23", "GV25", "GV26", "GV31", "GV32",
            "GV35", "GV36", "GV37", "GV38", "GV39", "GV40", "GV41", "GV46", "GV47", "GV48", "GV60",
            "GV61", "GV67", "GV68", "GV70", "GV71", "GV72",
        ],
        "a type of values, which the property tests of the types cover",
    ),
    (
        &["GP04", "GP14", "GP15"],
        "a named procedure: the algorithms have oracles of their own",
    ),
    (
        &["GE01", "GE02", "GE04", "GE05", "GE08", "GH01", "GP13"],
        "a reference to one of several objects: a generated database has one graph",
    ),
];

lpg_test! {
    /// Every construct and every pair of [`COMBINED`] is drawn often: in a
    /// million statements, those of a nightly run, at least 100 and 1 000
    /// times (rmp #594).
    fn every_construct_and_pair_is_drawn_often(ctx) {
        let share = if ctx.config.nightly { 1 } else { 50 };
        let mut alone: BTreeMap<String, usize> = BTreeMap::new();
        let mut pairs: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        let mut shared = 0;
        for _ in 0..1_000_000 / share {
            let s = any(ctx.rng());
            shared += usize::from(refusals(&s.query).contains(&Refusal::Shares));
            let seen = s.query.features();
            for pair in tally::pairs(|n| seen.contains(n)) {
                *pairs.entry(pair).or_default() += 1;
            }
            for f in seen {
                *alone.entry(f).or_default() += 1;
            }
        }
        println!("{alone:#?}{pairs:?}");
        assert_eq!(shared, 0, "selections that share an inner variable (rmp #614)");
        let mut rare: Vec<String> = Vec::new();
        for c in CONSTRUCTS {
            let n = alone.get(*c).copied().unwrap_or(0);
            if n < 100 / share {
                rare.push(format!("{c}: {n}"));
            }
        }
        // Every feature of the coverage table is drawn, or left out by name.
        let table = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/features/coverage.tsv");
        for line in std::fs::read_to_string(table).unwrap().lines().skip(1) {
            let code = line.split('\t').next().unwrap();
            let out = LEFT_OUT.iter().any(|(codes, _)| codes.contains(&code));
            let n = alone.get(code).copied().unwrap_or(0);
            if out == (n >= 100 / share) {
                rare.push(format!("{code}: {n}, left out: {out}"));
            }
        }
        for inner in SetOp::ALL {
            for op in SetOp::ALL {
                let name = SetOp::in_braces(inner, op);
                let n = alone.get(&name).copied().unwrap_or(0);
                if n < 100 / share {
                    rare.push(format!("{name}: {n}"));
                }
            }
        }
        for (i, a) in COMBINED.iter().enumerate() {
            for (j, b) in COMBINED.iter().enumerate().skip(i + 1) {
                let n = pairs.get(&(i, j)).copied().unwrap_or(0);
                if n < 1_000 / share {
                    rare.push(format!("{} with {}: {n}", a[0], b[0]));
                }
            }
        }
        assert_eq!(rare, Vec::<String>::new());
    }
}

lpg_test! {
    /// A statement whose operators write spill files has its answer (rmp
    /// #467).
    fn a_spilled_statement_gives_the_answer(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        let rt = ctx.runtime();
        let (mut spilled, mut judged) = (0, 0);
        let (mut left, mut extra) = (rounds(ctx, 25), 20);
        // Few statements may spill none: then some more.
        while left > 0 || (spilled == 0 && extra > 0) {
            if left == 0 {
                (left, extra) = (25, extra - 1);
            }
            let sink = Arc::new(RecordingSink::default());
            let mut options = crate::Options::new(Arc::new(AllowAll));
            options.metrics = Some(sink.clone());
            let db = rt.block_on(ctx.new_database_with(options));
            let mut lpg = Lpg::new(&rt, db, &Graph::default());
            let g = loop {
                let g = graph(ctx.rng());
                if g.nodes.len() == 8 {
                    break g;
                }
            };
            lpg.load(&rt, &g);
            let batch = left.min(STATEMENTS_OF_ONE_DATABASE);
            left -= batch;
            for _ in 0..batch {
                let s = Gen::wide(ctx.rng());
                let before = sink.snapshot();
                let v = check_with(&rt, &mut lpg, &g, &s, Setting::Spill);
                let bytes = sink.snapshot().since(&before).counter(SPILL_BYTES);
                spilled += usize::from(bytes > 0);
                judged += usize::from(!matches!(v, Verdict::Skipped(_)));
                if let Verdict::Wrong(_, why) = v {
                    panic!("{why}\n{}", describe(&g, &s));
                }
            }
            finish(ctx, &rt, lpg);
        }
        println!("{judged} judged, {spilled} spilled");
        assert!(spilled > 0, "no statement spilled");
    }
}

/// rmp #651: an instant plus or minus a duration whose components are at the
/// ends of `i64` gives in lpg and in the reference the same value or the same
/// error; the reference overflowed.
#[test]
fn durations_at_the_ends_of_their_range_are_added_as_the_reference_adds_them() {
    use crate::query::expr::{ArithOp, arith};
    let dt = jiff::civil::date(1970, 1, 1).at(0, 0, 0, 0);
    let time = |offset| {
        Value::ZonedTime(crate::types::ZonedTime {
            time: dt.time(),
            offset,
        })
    };
    let instants = [
        Value::Date(dt.date()),
        Value::LocalDateTime(dt),
        Value::LocalTime(dt.time()),
        time(3_600),
        Value::ZonedDateTime(Box::new(crate::types::ZonedDateTime::new(
            dt.to_zoned(jiff::tz::TimeZone::UTC).unwrap(),
        ))),
    ];
    let ends = [i64::MIN, i64::MIN + 1, -1, 0, 1, i64::MAX];
    let mut failed = 0;
    for months in ends {
        for days in ends {
            for seconds in ends {
                for nanos in [0, 1, 999_999_999] {
                    let Some(d) = IsoDuration::new(months, days, seconds, nanos) else {
                        continue;
                    };
                    for x in &instants {
                        for (op, ours) in [(Op::Add, ArithOp::Add), (Op::Sub, ArithOp::Sub)] {
                            let d = Value::from(d);
                            let got = arith(ours, x, &d).map_err(|e| e.code().to_owned());
                            let want = super::value::arithmetic(op, x, &d).map_err(|f| match f {
                                super::value::Fault::Code(c) => c.to_owned(),
                                f => panic!("{f:?}"),
                            });
                            failed += usize::from(want.is_err());
                            assert_eq!(got, want, "{x:?} {op:?} {d:?}");
                        }
                    }
                }
            }
        }
    }
    assert!(failed > 0);
}
