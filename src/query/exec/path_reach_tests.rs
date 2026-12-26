//! The work of a selection over walks whose states differ only in what makes one
//! no better than another: the conditions held for a later variable and the
//! iterations of a bounded quantifier (rmp #635). The entries read are counted,
//! not the time.

use super::path_join_tests::check_on;
use super::tests::support::{rows, session};
use super::{Params, collect, profile};
use crate::storage::engine::Engine;
use crate::tx::Isolation;
use crate::tx::tests::db;

/// The rows of `text` and the index entries that its path matcher read.
fn work(e: &Engine, text: &str) -> (usize, u64) {
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut c = profile(text, &mut tx, &session(), &Params::new()).unwrap();
    let n = collect(&mut c, &mut tx).unwrap().len();
    let (mut entries, mut rest) = (0, vec![c.profile().unwrap()]);
    while let Some(mut d) = rest.pop() {
        if d.name == "PathMatch" {
            entries += d.profile.unwrap().entries_read;
        }
        rest.append(&mut d.children);
    }
    (n, entries)
}

/// Without the rule each set of edges walked is a state: 107 928 entries over 4
/// edges, about 20 times as many for each edge more.
#[test]
fn a_held_condition_does_not_make_a_state_of_each_set_of_edges() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (a:A), (b:B), (a)-[:R {w: 1}]->(b), (a)-[:R {w: 1}]->(b), \
         (b)-[:R {w: 1}]->(a), (b)-[:R {w: 1}]->(a), (b)-[:R {w: 1}]->(b)",
    );
    let (rows, entries) = work(
        &e,
        "MATCH REPEATABLE ELEMENTS p = SHORTEST 2 GROUPS (a) ((b:B|A)-[]-{1,2}(c) | \
         ()-[e WHERE ((e.w > 2) OR (e.w <> d.w))]-{2,}(d)) () RETURN p, e, a, b, c, d",
    );
    assert_eq!(rows, 50);
    assert!(entries < 20_000, "{entries} entries");
}

/// Nor does each count of iterations: with a higher bound the search ends as
/// soon.
#[test]
fn a_higher_bound_of_a_quantifier_reads_no_more() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (a:A {i: 1}), (b:A {i: 2}), (c:A {i: 3}), (a)-[:R]->(c), (a)-[:R]->(c), \
         (a)-[:R]->(c), (c)-[:R]->(c), (c)-[:R]->(c), (a)-[:R]->(b), (b)-[:R]->(a), \
         (c)-[:R]->(a)",
    );
    let of = |most: u32| {
        let text = format!(
            "MATCH REPEATABLE ELEMENTS p = SHORTEST 2 GROUPS (a) (() ((c)-[]->() |+| ()->(:A)) \
             (:A)<-[e]-(d) WHERE d.i <= z.i){{0,{most}}} (z:A) RETURN p, e, c, d"
        );
        work(&e, &text)
    };
    let few = of(4);
    assert_eq!(few.0, 691);
    assert_eq!(of(6), few);
}

// The node that a held condition waits for is never the last one: the end
// nodes are bound before the search, so nothing waits for them. An edge `:L`
// follows it. A state without a condition and without an open bounded
// quantifier covers no other, so some patterns start with [`FIRST`], whose
// condition every state after it holds.

/// An edge `:F` from a node 0, with a condition that waits for `z`.
const FIRST: &str = "({k: 0}) (()-[f:F WHERE f.w <= z.w]->())+";

/// 1 to 3 over 2, with edges `:X` of `w` 1 and `:Y`: the state after the first
/// holds a condition, that after the second does not.
const FORK: &str = "INSERT (a {k: 1}), (b {k: 2}), (c {k: 3, w: 5}), (a)-[:X {w: 1}]->(b), \
                    (a)-[:Y {w: 1}]->(b), (b)-[:Z]->(c), (c)-[:L]->()";

/// Paths of one length are in one group, whatever their states hold.
#[test]
fn a_state_of_equal_length_is_kept() {
    let mut cases = Vec::new();
    for (held, free) in [("X", "Y"), ("Y", "X")] {
        let held = format!("()-[e:{held} WHERE e.w <= z.w]->()");
        let free = format!("()-[:{free}|Z]->()");
        for of in [format!("{held} | {free}"), format!("{free} | {held}")] {
            for (selector, open, close) in [
                ("ALL SHORTEST", "", ""),
                ("SHORTEST 1 GROUPS", "", ""),
                ("SHORTEST 2", "", ""),
                ("SHORTEST 2 GROUPS", "", ""),
                ("SHORTEST 2 TRAIL GROUPS", "", ""),
                ("SHORTEST 2 GROUPS", "(ACYCLIC ", ")"),
            ] {
                cases.push(format!(
                    "MATCH REPEATABLE ELEMENTS {selector} (a {{k: 1}}) \
                     {open}({of}){{1,3}}{close} (z {{k: 3}})-[:L]->() RETURN COUNT(*)"
                ));
            }
        }
    }
    let cases: Vec<(&str, &str)> = cases.iter().map(|c| (&**c, "2")).collect();
    check_on(FORK, &cases);
}

/// The second group is one edge longer and holds a condition. When the
/// condition of the shorter one fails, the longer one is all there is.
#[test]
fn a_longer_state_is_kept_until_the_groups_are_full() {
    let text = |selector: &str| {
        format!(
            "MATCH REPEATABLE ELEMENTS p = {selector} (a {{k: 1}}) \
             (()-[e:X WHERE e.w <= z.w]->() | ()-[:Y]->())+ (z {{k: 3}})-[:L]->() \
             RETURN PATH_LENGTH(p)"
        )
    };
    let end = "(b)-[:Y]->(c), (c)-[:L]->()";
    let nodes = "INSERT (a {k: 1}), (m {k: 0}), (b {k: 2}), (c {k: 3, w: 5})";
    let both = format!("{nodes}, (a)-[:Y]->(b), (a)-[:Y]->(m), (m)-[:X {{w: 1}}]->(b), {end}");
    let one = format!("{nodes}, (a)-[:X {{w: 9}}]->(b), (a)-[:Y]->(m), (m)-[:Y]->(b), {end}");
    for (graph, wants) in [
        (both, ["3", "3; 4", "3; 4", "3; 4", "3"]),
        (one, ["4", "4", "4", "4", "4"]),
    ] {
        let cases: Vec<(String, &str)> = [
            "SHORTEST 1 GROUPS",
            "SHORTEST 2 GROUPS",
            "SHORTEST 3 GROUPS",
            "ANY 2",
            "ANY SHORTEST",
        ]
        .into_iter()
        .map(text)
        .zip(wants)
        .collect();
        let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (&**t, *w)).collect();
        check_on(&graph, &cases);
    }
}

/// Two operands that give one match, with and without a condition, are one of
/// the `k` paths; those of `|+|` are two.
#[test]
fn a_match_found_twice_counts_once() {
    let graph = "INSERT (a {k: 1}), (b {k: 2}), (c {k: 3, w: 5}), (a)-[:R {w: 1}]->(b), \
                 (a)-[:R {w: 2}]->(b), (b)-[:Z]->(c), (c)-[:L]->()";
    let mut cases = Vec::new();
    for (one, two) in [("WHERE e.w <= z.w", ""), ("", "WHERE e.w <= z.w")] {
        for (of, selector, want) in [
            ("|", "SHORTEST 1", "1"),
            ("|", "SHORTEST 2", "2"),
            ("|", "SHORTEST 3", "2"),
            ("|", "ANY 2", "2"),
            ("|", "ALL SHORTEST", "2"),
            ("|+|", "SHORTEST 2", "2"),
            ("|+|", "SHORTEST 3", "3"),
            ("|+|", "SHORTEST 4", "4"),
            ("|+|", "ALL SHORTEST", "4"),
        ] {
            cases.push((
                format!(
                    "MATCH REPEATABLE ELEMENTS {selector} (a {{k: 1}}) \
                     (()-[e:R {one}]->() {of} ()-[e:R {two}]->()) ()-[:Z]->(z {{k: 3}}) \
                     -[:L]->() RETURN COUNT(*)"
                ),
                want,
            ));
        }
    }
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (&**t, *w)).collect();
    check_on(graph, &cases);
}

/// A match found with and without a condition is one of the `k`, so the one
/// that comes only with the condition is kept.
#[test]
fn a_match_of_two_states_is_not_two_matches() {
    let held = "()-[e:R WHERE e.w <= z.w]->()-[:G|H]->()";
    let free = "()-[e:R]->()-[:G]->()";
    for (one, two) in [("G", "H"), ("H", "G")] {
        let graph = format!(
            "INSERT ({{k: 0}})-[:F {{w: 1}}]->(a {{k: 1}}), (b), (c), (d {{k: 3, w: 5}}), \
             (a)-[:R {{w: 1}}]->(b), (b)-[:{one}]->(c), (b)-[:{two}]->(c), (c)-[:Z]->(d), \
             (d)-[:L]->()"
        );
        let mut cases = Vec::new();
        for of in [format!("{held} | {free}"), format!("{free} | {held}")] {
            for (selector, want) in [
                ("SHORTEST 1", "1"),
                ("SHORTEST 2", "2"),
                ("ANY 2", "2"),
                ("SHORTEST 3", "2"),
                ("ALL SHORTEST", "2"),
            ] {
                cases.push((
                    format!(
                        "MATCH REPEATABLE ELEMENTS {selector} {FIRST} (a {{k: 1}}) ({of}) \
                         ()-[:Z]->(z {{k: 3}})-[:L]->() RETURN COUNT(*)"
                    ),
                    want,
                ));
            }
        }
        let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (&**t, *w)).collect();
        check_on(&graph, &cases);
    }
}

/// A condition held with another value is another one: the edge of `w` 9 fails.
#[test]
fn the_values_held_count() {
    let of = |selector: &str, bounds: &str| {
        format!(
            "MATCH REPEATABLE ELEMENTS {selector} (a {{k: 1}}) \
             (()-[:N]->() | ()-[e:R WHERE e.w <= z.w]->()){bounds} (z {{k: 3}}) \
             -[:L]->() RETURN COUNT(*)"
        )
    };
    let mut cases = Vec::new();
    for bounds in ["{1,3}", "{2}", "+"] {
        for selector in [
            "ANY SHORTEST",
            "SHORTEST 2",
            "ALL SHORTEST",
            "SHORTEST 2 GROUPS",
        ] {
            cases.push(of(selector, bounds));
        }
    }
    let cases: Vec<(&str, &str)> = cases.iter().map(|c| (&**c, "1")).collect();
    for (one, two) in [(1, 9), (9, 1)] {
        let graph = format!(
            "INSERT (a {{k: 1}}), (b {{k: 2}}), (c {{k: 3, w: 5}}), \
             (a)-[:R {{w: {one}}}]->(b), (a)-[:R {{w: {two}}}]->(b), (b)-[:N]->(c), \
             (c)-[:L]->()"
        );
        check_on(&graph, &cases);
    }
}

/// In a scope with a mode the way on depends on the walk: node 2 is reached
/// over three edges, one of them `:S`, or over four that hold conditions, and
/// what follows takes the edge `:S`.
#[test]
fn a_walk_in_the_scope_of_a_mode_stands_for_no_other() {
    let graph = "INSERT ({k: 0})-[:F {w: 1}]->(a), (x {k: 2}), (y), (z {w: 5}), (b), (c), (d), \
                 (a)-[:P]->(y), (z)-[:P]->(x), (x)-[:Q]->(y), (y)-[:S]->(z), \
                 (a)-[:R {w: 1}]->(b), (b)-[:R {w: 1}]->(c), (c)-[:R {w: 1}]->(d), \
                 (d)-[:R {w: 1}]->(x), (z)-[:L]->()";
    let mut cases = Vec::new();
    for bounds in ["{1,5}", "{2,5}", "{3,4}", "+"] {
        for (mode, one, two) in [
            ("WALK", "7", "7; 8"),
            ("TRAIL", "8", "8"),
            ("ACYCLIC", "8", "8"),
            ("SIMPLE", "8", "8"),
        ] {
            for (selector, want) in [("ANY SHORTEST", one), ("SHORTEST 2 GROUPS", two)] {
                cases.push((
                    format!(
                        "MATCH REPEATABLE ELEMENTS p = {selector} {FIRST} ({mode} () \
                         (()-[:P|S]->() | ()-[e:R WHERE e.w <= z.w]->()){bounds} \
                         (x {{k: 2}})-[:Q]->()-[:S]->(z)-[:L]->()) RETURN PATH_LENGTH(p)"
                    ),
                    want,
                ));
            }
        }
    }
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (&**t, *w)).collect();
    check_on(graph, &cases);
}

/// On the path 1 to 9: node 3 is reached by one iteration of two edges and by
/// two of one; only after the first can another one follow.
#[test]
fn a_state_with_iterations_left_is_kept() {
    let graph = "INSERT ({k: 1})-[:R]->({k: 2})-[:R]->({k: 3})-[:R]->({k: 4})-[:R]->({k: 5}) \
                 -[:R]->({k: 6})-[:R]->({k: 7})-[:R]->({k: 8})-[:R]->({k: 9})";
    let mut cases = Vec::new();
    for (one, two) in [("-[]->", "-[]->()-[]->"), ("-[]->()-[]->", "-[]->")] {
        for (bounds, end, want) in [
            ("{1,2}", 5, "1"),
            ("{2}", 4, "1"),
            ("{2}", 5, "1"),
            ("{2,3}", 2, "0"),
            ("{2,3}", 5, "1"),
            ("{3,4}", 4, "1"),
            ("{3,4}", 3, "0"),
            ("{0,3}", 7, "1"),
            ("{1,3}", 7, "1"),
            ("{1,3}", 8, "0"),
            ("{1,4}", 9, "1"),
            ("{2,4}", 9, "1"),
        ] {
            cases.push((
                format!(
                    "MATCH REPEATABLE ELEMENTS ANY SHORTEST (a {{k: 1}}) \
                     (() ({one} | {two}) ()){bounds} (z {{k: {end}}}) RETURN COUNT(*)"
                ),
                want,
            ));
        }
    }
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (&**t, *w)).collect();
    check_on(graph, &cases);
}

/// `{2,4}`: node 2 is reached by one, two and three iterations of an edge.
/// The first has not made the minimum, so it stands for no other.
#[test]
fn a_state_below_the_minimum_covers_no_other() {
    let graph = "INSERT (a {k: 1}), (x {k: 2}), (b), (c), (d), (y {k: 3}), (z {k: 4}), \
                 (w {k: 5}), (a)-[:R]->(x), (a)-[:R]->(b), (b)-[:R]->(x), (a)-[:R]->(c), \
                 (c)-[:R]->(d), (d)-[:R]->(x), (x)-[:R]->(y), (y)-[:R]->(z), (z)-[:R]->(w)";
    let mut cases = Vec::new();
    for (selector, wants) in [
        ("ANY SHORTEST", ["2", "2", "3", "4"]),
        ("SHORTEST 1 GROUPS", ["2", "2", "3", "4"]),
        ("ANY 2", ["2; 3", "2; 3", "3; 4", "4"]),
        ("SHORTEST 2 GROUPS", ["2; 3", "2; 3", "3; 4", "4"]),
        ("SHORTEST 3 GROUPS", ["2; 3", "2; 3; 4", "3; 4", "4"]),
    ] {
        for (k, want) in (2..).zip(wants) {
            cases.push((
                format!(
                    "MATCH REPEATABLE ELEMENTS p = {selector} (a {{k: 1}}) \
                     (()-[]->()){{2,4}} (z {{k: {k}}}) RETURN PATH_LENGTH(p) AS n ORDER BY n"
                ),
                want,
            ));
        }
    }
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (&**t, *w)).collect();
    check_on(graph, &cases);
}

/// An iteration has one edge or two. Matches of one path with other numbers of
/// iterations are rows of their own, which the group variable tells apart.
#[test]
fn the_iterations_of_each_match_are_kept() {
    let path = "INSERT (a {k: 1}), (b {k: 2}), (c {k: 3}), (d {k: 4}), (f {k: 5}), \
                (a)-[:R]->(b), (b)-[:R]->(c), (c)-[:R]->(d), (d)-[:R]->(f)";
    let short = format!("{path}, (a)-[:R]->(c)");
    let text = |selector: &str, bounds: &str, filter: &str| {
        format!(
            "MATCH REPEATABLE ELEMENTS {selector} (a {{k: 1}}) \
             (()-[e]->() | ()-[e]->()-[]->()){bounds} (z {{k: 5}}) {filter} \
             RETURN SIZE(e) AS n ORDER BY n"
        )
    };
    let check = |graph: &str, cases: &[(&str, &str, &str, &str)]| {
        let cases: Vec<(String, &str)> = (cases.iter())
            .map(|(s, b, f, want)| (text(s, b, f), *want))
            .collect();
        let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (&**t, *w)).collect();
        check_on(graph, &cases);
    };
    // Four edges: 2+2, three orders of 2+1+1, and 1+1+1+1.
    check(
        path,
        &[
            ("ALL SHORTEST", "{1,4}", "", "2; 3; 3; 3; 4"),
            ("SHORTEST 2 GROUPS", "{1,4}", "", "2; 3; 3; 3; 4"),
            ("SHORTEST 9", "{1,4}", "", "2; 3; 3; 3; 4"),
            ("ALL SHORTEST", "{1,3}", "", "2; 3; 3; 3"),
            ("ALL SHORTEST", "{3,4}", "", "3; 3; 3; 4"),
            ("ALL SHORTEST", "{1,4}", "WHERE SIZE(e) = 4", "4"),
            ("ALL SHORTEST", "{1,4}", "WHERE SIZE(e) = 3", "3; 3; 3"),
        ],
    );
    // With the edge from 1 to 3 also three edges: 1+2, 2+1 and 1+1+1.
    check(
        &short,
        &[
            ("ALL SHORTEST", "{1,4}", "", "2; 2; 3"),
            ("SHORTEST 2 GROUPS", "{1,4}", "", "2; 2; 2; 3; 3; 3; 3; 4"),
            ("SHORTEST 2 GROUPS", "{1,3}", "", "2; 2; 2; 3; 3; 3; 3"),
            ("SHORTEST 2 GROUPS", "{3,4}", "", "3; 3; 3; 3; 4"),
            ("SHORTEST 1 GROUPS", "{4}", "", "4"),
            ("SHORTEST 2 GROUPS", "{1,4}", "WHERE SIZE(e) = 2", "2; 2; 2"),
            ("SHORTEST 1 GROUPS", "{1,4}", "WHERE SIZE(e) = 4", ""),
        ],
    );
}
