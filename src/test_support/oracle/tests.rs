use std::collections::BTreeMap;
use std::sync::Arc;

use rand::RngExt;

use crate::obs::names::store_size::SPILL_BYTES;
use crate::obs::recording::RecordingSink;
use crate::test_support::algo::AllowAll;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::test_support::random::TestContext;

use super::ast::{Dialect, print};
use super::eval::Graph;
use super::r#gen::{Gen, Statement, graph};
use super::laws::{broken, values};
use super::relations::{RELATIONS, holds, pick, subject};
use super::run::{Lpg, Verdict, check, describe};
use super::settings::{SETTINGS, Setting, check_with, index_everything, keeps_constraints};
use super::shrink::shrink;

/// The shrunk form of a failing statement.
pub(super) fn report(
    rt: &tokio::runtime::Runtime,
    lpg: &mut Lpg,
    g: Graph,
    s: Statement,
    class: &str,
    judge: &mut dyn FnMut(&tokio::runtime::Runtime, &mut Lpg, &Graph, &Statement) -> Verdict,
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
fn rounds(ctx: &mut TestContext, n: usize) -> usize {
    let n = if ctx.config.nightly { 50 * n } else { n };
    ctx.at_least(n)
}

/// `LPG_ORACLE_KEEP=n`: go on after a difference, up to `n`, and print all.
fn keep_going() -> usize {
    std::env::var("LPG_ORACLE_KEEP").map_or(1, |n| n.parse().unwrap())
}

/// Compares lpg with the reference evaluator on `graphs` graphs.
fn against_reference(ctx: &mut TestContext, graphs: usize, statements: usize) {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let rt = ctx.runtime();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut wrong = Vec::new();
    let db = rt.block_on(ctx.new_database());
    let mut lpg = Lpg::new(&rt, db, &Graph::default());
    'graphs: for _ in 0..graphs {
        let g = graph(ctx.rng());
        lpg.load(&rt, &g);
        for i in 0..statements {
            let s = if i % 5 == 4 {
                Gen::write(ctx.rng())
            } else {
                Gen::read(ctx.rng())
            };
            print(&s.query, Dialect::Gql).unwrap();
            let v = check(&rt, &lpg, &g, &s);
            let key = match &v {
                Verdict::Skipped(why) => format!("skipped: {why}"),
                Verdict::Wrong(c, _) => format!("wrong: {c}"),
                v => format!("{v:?}"),
            };
            *counts.entry(key).or_default() += 1;
            if let Verdict::Wrong(class, _) = v {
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
    let Lpg { db, session, .. } = lpg;
    drop(session);
    rt.block_on(db.close()).unwrap();
    assert!(
        wrong.is_empty(),
        "{} differences; the first: {}",
        wrong.len(),
        wrong[0]
    );
}

lpg_test! {
    /// lpg returns what the reference evaluator returns, and leaves the
    /// graph it leaves (rmp #467).
    fn the_answers_are_those_of_the_reference(ctx) {
        let graphs = rounds(ctx, 6);
        against_reference(ctx, graphs, 40);
    }
}

/// Judges a statement for one kind of check, by its number, with one draw of
/// its own.
type Judge<'a> =
    &'a dyn Fn(&tokio::runtime::Runtime, &mut Lpg, &Graph, &Statement, usize, usize) -> Verdict;

/// Runs `judge` on `statements` statements of each of `graphs` graphs, and
/// panics with every difference, shrunk.
fn over_graphs(
    ctx: &mut TestContext,
    graphs: usize,
    statements: usize,
    draw: &dyn Fn(&mut rand::rngs::ChaCha8Rng, &Graph) -> Statement,
    kinds: usize,
    prepare: &dyn Fn(&tokio::runtime::Runtime, &Lpg),
    judge: Judge<'_>,
) {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let rt = ctx.runtime();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut wrong = Vec::new();
    let db = rt.block_on(ctx.new_database());
    let mut lpg = Lpg::new(&rt, db, &Graph::default());
    prepare(&rt, &lpg);
    'graphs: for _ in 0..graphs {
        let g = graph(ctx.rng());
        lpg.load(&rt, &g);
        for _ in 0..statements {
            let s = draw(ctx.rng(), &g);
            let pick = pick(ctx.rng());
            for kind in 0..kinds {
                let v = judge(&rt, &mut lpg, &g, &s, kind, pick);
                let key = match &v {
                    Verdict::Skipped(why) => format!("{kind} skipped: {why}"),
                    Verdict::Wrong(c, _) => format!("{kind} wrong: {c}"),
                    v => format!("{kind} {v:?}"),
                };
                *counts.entry(key).or_default() += 1;
                if let Verdict::Wrong(class, _) = v {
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
        }
    }
    println!("{counts:#?}");
    let Lpg { db, session, .. } = lpg;
    drop(session);
    rt.block_on(db.close()).unwrap();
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

/// A read, or one time in five a write.
fn any(rng: &mut rand::rngs::ChaCha8Rng) -> Statement {
    if rng.random_range(0..5) == 0 {
        Gen::write(rng)
    } else {
        Gen::read(rng)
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
        let index = |rt: &tokio::runtime::Runtime, lpg: &Lpg| index_everything(rt, &lpg.db, lpg);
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
            for step in ["loaded", "checkpointed", "reopened", "restored"] {
                match step {
                    "checkpointed" => {
                        db.engine_handle().checkpoint().unwrap();
                    }
                    "reopened" | "restored" => {
                        let target = ctx.temp_dir().join(format!("oracle-backup-{round}"));
                        let location = db.inner.location.clone();
                        if step == "restored" {
                            std::fs::create_dir(&target).unwrap();
                            rt.block_on(db.backup(&target)).unwrap();
                        }
                        drop(lpg);
                        rt.block_on(db.close()).unwrap();
                        db = if step == "restored" {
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
            drop(lpg);
            rt.block_on(db.close()).unwrap();
        }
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
        let index = |rt: &tokio::runtime::Runtime, lpg: &Lpg| index_everything(rt, &lpg.db, lpg);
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
    "DELETE",
    "DELETE VALUE",
    "DETACH DELETE",
    "DISTINCT",
    "EXISTS",
    "FILTER",
    "FOR",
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
    "NEXT",
    "NEXT YIELD",
    "NOT",
    "NULLIF",
    "OFFSET",
    "OPTIONAL MATCH",
    "OR",
    "ORDER BY",
    "ORDER BY DESC",
    "ORDER BY statement",
    "PATH",
    "REMOVE",
    "RETURN",
    "SELECT",
    "SET",
    "SHORTEST k",
    "SHORTEST k GROUPS",
    "VALUE",
    "WHERE",
    "aggregate Avg",
    "aggregate Avg DISTINCT",
    "aggregate Collect",
    "aggregate Collect DISTINCT",
    "aggregate Count",
    "aggregate Count DISTINCT",
    "aggregate CountStar",
    "aggregate Max",
    "aggregate Max DISTINCT",
    "aggregate Min",
    "aggregate Min DISTINCT",
    "aggregate StddevPop",
    "aggregate StddevPop DISTINCT",
    "aggregate StddevSamp",
    "aggregate StddevSamp DISTINCT",
    "aggregate Sum",
    "aggregate Sum DISTINCT",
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
    "edge left",
    "edge left or right",
    "edge right",
    "element WHERE",
    "element properties",
    "function AbsDuration",
    "function Between",
    "function BetweenMonths",
    "function BetweenSeconds",
    "function Cardinality",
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
    "label",
    "label AND",
    "label NOT",
    "label OR",
    "list",
    "literal",
    "parameter",
    "path variable",
    "property",
    "quantified path",
    "searched CASE",
    "several path patterns",
    "simple CASE",
    "unary minus",
    "unbounded edge",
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
        let g = graph(ctx.rng());
        lpg.load(&rt, &g);
        let mut constructs: BTreeMap<String, usize> = BTreeMap::new();
        let mut operators: BTreeMap<String, usize> = BTreeMap::new();
        for _ in 0..1_500 {
            let s = any(ctx.rng());
            for f in s.query.features() {
                *constructs.entry(f).or_default() += 1;
            }
            let (text, params) = print(&s.query, Dialect::Gql).unwrap();
            let mut plans = vec![rt.block_on(lpg.session.explain(&text, params)).unwrap()];
            while let Some(p) = plans.pop() {
                *operators.entry(p.name.clone()).or_default() += 1;
                plans.extend(p.children.iter().cloned());
            }
        }
        println!("{constructs:#?}{operators:#?}");
        let missing = |all: &[&str], seen: &BTreeMap<String, usize>| -> Vec<String> {
            let all = all.iter().filter(|x| !seen.contains_key(**x));
            all.map(|x| (*x).to_owned()).collect()
        };
        assert_eq!(missing(CONSTRUCTS, &constructs), Vec::<String>::new());
        assert_eq!(missing(OPERATORS, &operators), Vec::<String>::new());
        let Lpg { db, session, .. } = lpg;
        drop(session);
        rt.block_on(db.close()).unwrap();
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
        let (mut spilled, mut judged) = (0, 0);
        for _ in 0..rounds(ctx, 25) {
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
        println!("{judged} judged, {spilled} spilled");
        assert!(spilled > 0, "no statement spilled");
        let Lpg { db, session, .. } = lpg;
        drop(session);
        rt.block_on(db.close()).unwrap();
    }
}
