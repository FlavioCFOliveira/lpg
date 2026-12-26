//! The pairs of match mode and path mode that the generated path patterns
//! have (rmp #571).

use std::collections::BTreeMap;

use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;

use super::ast::Clause;
use super::eval::Reference;
use super::path::Mode;
use super::path_gen::{small_graph, statement};

/// The statements that `the_matches_are_all_the_walks` compares have every
/// pair of a match mode and a path mode, with a selector and without one, each
/// often, and each also with matches.
#[test]
fn every_pair_of_match_mode_and_path_mode_is_drawn() {
    let mut rng = ChaCha8Rng::seed_from_u64(3);
    let mut seen: BTreeMap<(bool, String, bool), (usize, usize)> = BTreeMap::new();
    for _ in 0..3_000 {
        let s = statement(&mut rng);
        let mut r = Reference::new(small_graph(&mut rng));
        r.fuel = 200_000;
        let matched = r.run(&s.query).is_ok_and(|a| !a.rows.is_empty());
        for c in &s.query.clauses {
            let Clause::Match { rules, paths, .. } = c else {
                continue;
            };
            for p in paths {
                let prefix = rules.prefix(p);
                if let Some(mode) = prefix.mode {
                    let key = (
                        rules.repeats(),
                        format!("{mode:?}"),
                        prefix.select.is_some(),
                    );
                    let n = seen.entry(key).or_default();
                    n.0 += 1;
                    n.1 += usize::from(matched);
                }
            }
        }
    }
    println!("{seen:#?}");
    for repeats in [false, true] {
        for mode in [Mode::Walk, Mode::Trail, Mode::Simple, Mode::Acyclic] {
            for selects in [false, true] {
                let key = (repeats, format!("{mode:?}"), selects);
                let (drawn, matched) = seen.get(&key).copied().unwrap_or_default();
                assert!(
                    drawn >= 30 && matched >= 10,
                    "{key:?}: {drawn} drawn, {matched} with matches"
                );
            }
        }
    }
}
