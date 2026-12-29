//! That a defect is found and shrunk to a statement a person can read
//! (rmp #594).

use tokio::runtime::Runtime;

use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;

use super::ast::{Dialect, print};
use super::eval::Graph;
use super::r#gen::{Gen, Statement, graph};
use super::path_gen::{small_graph, statement};
use super::run::{Lpg, Verdict, expected_within, judge, writes};
use super::shrink::shrink;
use super::tests::{COMBINED, finish};

/// The steps of the reference for one candidate. The shrinker tries thousands
/// of them, so a statement that needs more is not drawn, nor shrunk to.
const STEPS: u32 = 10_000;

lpg_test! {
    /// A row lost by each construct of [`COMBINED`], and by some others, is
    /// found, and shrunk to a statement of at most 200 characters (rmp #594).
    fn a_planted_defect_shrinks(ctx) {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        let rt = ctx.runtime();
        let db = rt.block_on(ctx.new_database());
        let mut lpg = Lpg::new(&rt, db, &Graph::default());
        let mut long = Vec::new();
        let others = ["G080", "G110", "G111", "GA05", "GA06", "GF11", "GP10", "GQ01", "GQ16", "GQ17", "GQ22", "GQ23"];
        for name in COMBINED.into_iter().flatten().copied().chain(others) {
            // lpg, but a statement with the construct loses its last row.
            let judged = |rt: &Runtime, lpg: &mut Lpg, g: &Graph, s: &Statement| {
                if writes(s) || !s.query.features().contains(name) {
                    return Verdict::Skipped("another statement");
                }
                let want = match expected_within(g, s, STEPS) {
                    Ok((want, _)) => want,
                    Err(_) => return Verdict::Skipped("not judged"),
                };
                let mut got = lpg.run(rt, &s.query);
                if let Ok(rows) = &mut got {
                    rows.pop();
                }
                judge(s, &want, &got)
            };
            let mut found = None;
            for n in 0..20_000 {
                let g = if n % 2 == 0 { graph(ctx.rng()) } else { small_graph(ctx.rng()) };
                let s = if n % 2 == 0 { Gen::read(ctx.rng()) } else { statement(ctx.rng()) };
                if !s.query.features().contains(name) {
                    continue;
                }
                lpg.load(&rt, &g);
                if let Verdict::Wrong(class, _) = judged(&rt, &mut lpg, &g, &s) {
                    found = Some((g, s, class));
                    break;
                }
            }
            let Some((g, s, class)) = found else {
                long.push(format!("{name}: the lost row is not found"));
                continue;
            };
            let mut loaded = g.clone();
            let (_, s) = shrink(g, s, 6_000, &mut |g, s| {
                if *g != loaded {
                    lpg.load(&rt, g);
                    loaded = g.clone();
                }
                matches!(judged(&rt, &mut lpg, g, s), Verdict::Wrong(c, _) if c == class)
            });
            let text = print(&s.query, Dialect::Gql).unwrap().0;
            println!("{name}: {text}");
            if text.len() > 200 {
                long.push(format!("{name}: {text}"));
            }
        }
        assert_eq!(long, Vec::<String>::new());
        finish(ctx, &rt, lpg);
    }
}
