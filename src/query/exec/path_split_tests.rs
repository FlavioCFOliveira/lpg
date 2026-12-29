//! One row for each path that several quantifiers can share out in several
//! ways, as in `->*->*` (rmp #572): "If two different rigid patterns yield the
//! same reduced path binding, then a single copy of the path binding is kept"
//! ("Graph Pattern Matching in GQL and SQL/PGQ", SIGMOD 2022, section 6.5).
//! The answers are worked out by hand, on one small graph.

use super::path_join_tests::check_on;
use super::tests::support::{rows_in, session};
use crate::query::exec::{Params, explain};
use crate::query::plan::Description;
use crate::tx::Isolation;
use crate::tx::tests::db;

/// Two parallel edges from node 1 to node 2, one from there to node 3, and a
/// loop there. Its trails have, from node 1, the lengths 0, 1 (two), 2 (two)
/// and 3 (two); from node 2, 0, 1 and 2; from node 3, 0 and 1.
const GRAPH: &str = "INSERT (a {k: 1})-[:R {w: 1}]->(b {k: 2})-[:R {w: 2}]->(c {k: 3}), \
     (a)-[:R {w: 3}]->(b), (c)-[:R {w: 4}]->(c)";

/// Every path once, under each path mode, and in a count.
#[test]
fn a_path_split_in_several_ways_is_one_row() {
    let from_1 = [
        ("", "->*->*", "0; 1; 1; 2; 2; 3; 3"),
        ("", "->+->+", "2; 2; 3; 3"),
        ("", "->{1,2}->{1,2}", "2; 2; 3; 3"),
        ("", "->{1,2}->{1,2}->{1,2}", "3; 3"),
        ("", "->{0,1}(->->){0,1}->{0,1}", "0; 1; 1; 2; 2; 3; 3"),
        ("", "((->{1,2})->{1,2})", "2; 2; 3; 3"),
        // One of them alone can take the edges in one way only.
        ("", "->{1}->{1,2}", "2; 2; 3; 3"),
        // The path modes. The loop comes after two other edges.
        ("TRAIL", "->{0,2}->{0,2}", "0; 1; 1; 2; 2; 3; 3"),
        ("ACYCLIC", "->{0,2}->{0,2}", "0; 1; 1; 2; 2"),
        ("SIMPLE", "->{0,2}->{0,2}", "0; 1; 1; 2; 2"),
        ("WALK", "->{0,2}->{0,2}", "0; 1; 1; 2; 2; 3; 3"),
    ];
    let mut cases: Vec<(String, &str)> = from_1
        .iter()
        .map(|(mode, steps, want)| {
            let text = format!("MATCH p = {mode} (a {{k: 1}}){steps}(b) RETURN PATH_LENGTH(p)");
            (text, *want)
        })
        .collect();
    // From the loop alone: walks of up to four edges.
    for (mode, want) in [
        ("WALK", "0; 1; 2; 3; 4"),
        ("TRAIL", "0; 1"),
        ("SIMPLE", "0; 1"),
        ("ACYCLIC", "0"),
    ] {
        cases.push((
            format!(
                "MATCH REPEATABLE ELEMENTS p = {mode} (a {{k: 3}})->{{0,2}}->{{0,2}}(b) \
                 RETURN PATH_LENGTH(p)"
            ),
            want,
        ));
    }
    for (text, want) in [
        ("MATCH ->*->* RETURN COUNT(*)", "12"),
        ("MATCH ->+->+ RETURN COUNT(*)", "5"),
        (
            "MATCH (a)->*(b), (a)->*->*(b) RETURN COUNT(DISTINCT a)",
            "3",
        ),
        // To a node that is bound.
        (
            "MATCH (b {k: 3}) MATCH p = (a {k: 1})->+->+(b) RETURN PATH_LENGTH(p)",
            "2; 2; 3; 3",
        ),
        ("OPTIONAL MATCH ({k: 3})->+->+(b) RETURN b.k", "NULL"),
    ] {
        cases.push((text.to_string(), want));
    }
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check_on(GRAPH, &cases);
}

/// The statement of `LPG_TEST_SEED=A241688F0E3D168`: a path of both loops is
/// two edges of the first step, or one of each. `R | R` is one edge pattern, so
/// no union is left to merge them.
#[test]
fn two_loops_give_each_of_their_paths_once() {
    check_on(
        "INSERT (n)-[:R]->(n), (n)-[:R]->(n)",
        &[
            (
                "MATCH p3 = <~[]~{1,2} -/(R | R)*/-> RETURN PATH_LENGTH(p3)",
                "1; 1; 2; 2",
            ),
            (
                "MATCH p3 = <~[]~{1,2} -/(R | R)*/-> RETURN p3 \
                 NEXT RETURN COUNT(*), COUNT(DISTINCT p3)",
                "4, 4",
            ),
        ],
    );
}

/// What a variable is bound to, and where, still tells matches apart.
#[test]
fn a_variable_tells_the_ways_apart() {
    check_on(
        GRAPH,
        &[
            // The node between the steps: 2, or 3 before the loop.
            (
                "MATCH (a {k: 1})->+(m)->+(b) RETURN m.k",
                "2; 2; 2; 2; 3; 3",
            ),
            // The edges of the first step.
            (
                "MATCH (a {k: 1})-[e]->+->+(b) RETURN SIZE(e)",
                "1; 1; 1; 1; 2; 2",
            ),
            (
                "MATCH (a {k: 1})->+-[e]->+(b) RETURN SIZE(e)",
                "1; 1; 1; 1; 2; 2",
            ),
            // The step before `m` is apart from the two after it.
            (
                "MATCH (a {k: 1})->{1}(m)->{0,2}->{0,2}(b) RETURN m.k",
                "2; 2; 2; 2; 2; 2",
            ),
            // The lists of a nested quantifier differ: [[1], [2, 4]] and
            // [[1, 2], [4]] (TS-20). Without the variable, nothing does.
            (
                "MATCH (a {k: 1})((-[e]->){1,2}){2}(b) RETURN SIZE(e)",
                "2; 2; 2; 2; 2; 2",
            ),
            ("MATCH (a {k: 1})((->){1,2}){2}(b) RETURN b.k", "3; 3; 3; 3"),
        ],
    );
}

/// An operand of `|+|` counts with its place in the path, as a variable does,
/// whether or not the pattern names one (DECISION 5072).
#[test]
fn an_operand_of_an_alternation_counts_where_it_is_taken() {
    const CHAIN: &str = "INSERT (a {k: 1})-[:R]->(b {k: 2})-[:R]->(c {k: 3})";
    // An edge is taken by the operand (T) or without it (P).
    const STEP: &str = "((-[:R]-> |+| -[:S]->) | -[:R]->)";
    let cases = [
        // TT, TP, PT, PP.
        (format!("MATCH {STEP}{{2}} RETURN COUNT(*)"), "4"),
        // Two paths of one edge, T or P, and one of two edges.
        (format!("MATCH {STEP}{{1,2}} RETURN COUNT(*)"), "8"),
        // The ways to nest the iterations are not told apart.
        (format!("MATCH ({STEP}{{1,2}}){{1,2}} RETURN COUNT(*)"), "8"),
        // Two paths of one edge with two operands each; on the path of two
        // edges, two operands at two places.
        (
            "MATCH ()-[]->*() (-[]-> |+| -[]->) ()-[]->*() RETURN COUNT(*)".to_string(),
            "8",
        ),
        // Two operands of one alternation at one place.
        (
            "MATCH (a {k: 1})(() |+| ())->*->*(b) RETURN COUNT(*)".to_string(),
            "6",
        ),
        // A selector counts them.
        (
            format!("MATCH ANY 5 PATHS (a {{k: 1}}){STEP}{{2}}(b {{k: 3}}) RETURN COUNT(*)"),
            "4",
        ),
        (
            format!("MATCH SHORTEST 3 PATHS (a {{k: 1}}){STEP}{{1,2}}(b {{k: 3}}) RETURN COUNT(*)"),
            "3",
        ),
        (
            format!("MATCH ALL SHORTEST (a {{k: 1}}){STEP}{{1,2}}(b {{k: 3}}) RETURN COUNT(*)"),
            "4",
        ),
        (
            format!("MATCH (a) WHERE EXISTS {{ (a){STEP}{{2}}() }} RETURN a.k"),
            "1",
        ),
    ];
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check_on(CHAIN, &cases);

    // `LPG_TEST_SEED=B135D2988377C64B`, on a loop. An iteration is one edge by
    // the operand, or one or two without it. `n2` tells where each ends:
    // 3 + 9 and 3 + 9 + 27. Without it, a match is its length and the edges
    // taken by the operand. Up to two iterations: 2 + 4 + 3 + 1 for the lengths
    // 1 to 4; up to three: 2 + 4 + 8 + 8 + 4 + 1 for 1 to 6.
    let either = "<-/(S |+| R) | (R){1,2}/-";
    let cases: Vec<(String, &str)> = [
        (" (n2)", 2, "12"),
        (" (n2)", 3, "39"),
        ("", 2, "10"),
        ("", 3, "27"),
    ]
    .iter()
    .map(|(name, max, want)| {
        let text = format!("MATCH REPEATABLE ELEMENTS ({either}{name}){{1,{max}}} RETURN COUNT(*)");
        (text, *want)
    })
    .collect();
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check_on("INSERT (n)-[:R]->(n)", &cases);
}

/// The places are those of the pattern, from whichever end the search comes.
#[test]
fn a_place_does_not_depend_on_the_direction_of_the_search() {
    let mut cases: Vec<(String, &str)> = Vec::new();
    for (from, steps, to, want) in [
        // The operand starts at node 1, with one edge or with two.
        (1, "(->{1,2} |+| -[:S]->)->{0,1}", 3, "1"),
        // It starts at node 1 or at node 2.
        (1, "->{0,1}(->{1,2} |+| -[:S]->)", 3, "2"),
        // `p` counts at its last node, after `x` and `y` in both operands.
        (1, "((p = (x)->(y)) | (x)(p = ()->(y)))", 2, "1"),
        // Here `y` comes before `p`, or after it.
        (1, "((p = (x)->(y)) | (p = (x)->())(y))", 2, "2"),
        // The same where it starts: the last node is one.
        (1, "((x)(p = ()->(y)) | (p = (x)->(y)))", 2, "1"),
    ] {
        for text in [
            format!("MATCH (a {{k: {from}}}) MATCH (a){steps}(b {{k: {to}}}) RETURN COUNT(*)"),
            format!("MATCH (b {{k: {to}}}) MATCH (a {{k: {from}}}){steps}(b) RETURN COUNT(*)"),
        ] {
            cases.push((text, want));
        }
    }
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check_on(
        "INSERT (a {k: 1})-[:R]->(b {k: 2})-[:R]->(c {k: 3})",
        &cases,
    );
}

/// Such path patterns still read each other's variables, as the lists that the
/// join plan matches do.
#[test]
fn conditions_between_split_path_patterns_wait() {
    check_on(
        GRAPH,
        &[
            // Paths of two edges or more, whose first nodes are 1 (four, to
            // node 3) and 2 (one, over the loop to node 3).
            (
                "MATCH REPEATABLE ELEMENTS TRAIL (a)->+->+(b WHERE b.k = d.k), \
                 TRAIL (c WHERE c.k < a.k)->+->+(d) RETURN a.k, c.k",
                "2, 1; 2, 1; 2, 1; 2, 1",
            ),
            (
                "MATCH REPEATABLE ELEMENTS TRAIL ((a)->+->+(b) WHERE a.k = d.k + 1), \
                 TRAIL (c WHERE c.k = b.k)->*->*(d) RETURN COUNT(*)",
                "0",
            ),
            (
                "MATCH REPEATABLE ELEMENTS TRAIL ((a)->+->+(b) WHERE a.k = d.k - 1), \
                 TRAIL (c WHERE c.k = b.k)->*->*(d) RETURN a.k",
                "2; 2",
            ),
        ],
    );
}

/// A selector counts each path once.
#[test]
fn a_selection_counts_a_split_path_once() {
    let walks = "REPEATABLE ELEMENTS";
    let cases: Vec<(String, &str)> = [
        ("", "ANY SHORTEST", "2"),
        ("", "ALL SHORTEST", "2; 2"),
        ("", "SHORTEST 3 PATHS", "2; 2; 3"),
        ("", "SHORTEST 9 PATHS", "2; 2; 3; 3"),
        ("", "SHORTEST 2 GROUPS", "2; 2; 3; 3"),
        ("", "ANY 9 PATHS", "2; 2; 3; 3"),
        (walks, "SHORTEST 5 PATHS", "2; 2; 3; 3; 4"),
        (walks, "SHORTEST 3 GROUPS", "2; 2; 3; 3; 4; 4"),
        (walks, "SHORTEST 5 TRAIL PATHS", "2; 2; 3; 3"),
    ]
    .iter()
    .map(|(mode, selector, want)| {
        let text = format!(
            "MATCH {mode} p = {selector} (a {{k: 1}})->+->+(b {{k: 3}}) RETURN PATH_LENGTH(p)"
        );
        (text, *want)
    })
    .chain([(
        "MATCH ANY 3 PATHS (a {k: 1})->+->+(b {k: 3}) RETURN COUNT(*)".to_string(),
        "3",
    )])
    .collect();
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check_on(GRAPH, &cases);
}

/// `EXISTS` needs one match, so it does not merge them: it keeps the join
/// plan, unless a selector counts the paths. A pattern inside its conditions
/// is on its own again.
#[test]
fn an_exists_predicate_does_not_merge() {
    check_on(
        GRAPH,
        &[
            ("MATCH (a) WHERE EXISTS { (a)->+->+() } RETURN a.k", "1; 2"),
            (
                "MATCH (a) WHERE EXISTS { MATCH (a)->+->+->+() } RETURN a.k",
                "1",
            ),
            (
                "MATCH (a) WHERE EXISTS { MATCH (a)->*->*() RETURN COUNT(*) AS n \
                 NEXT FILTER n = 7 RETURN n } RETURN a.k",
                "1",
            ),
            // Seven paths from node 1 and three from node 2.
            (
                "MATCH (a) WHERE EXISTS { MATCH (a)->*->*() RETURN 1 AS x OFFSET 3 } RETURN a.k",
                "1",
            ),
            (
                "MATCH (a) WHERE EXISTS { MATCH (a) \
                 WHERE VALUE { MATCH (a)->*->*() RETURN COUNT(*) } = 7 } RETURN a.k",
                "1",
            ),
        ],
    );
    let (_d, e) = db();
    let matcher = |text: &str| {
        fn find(d: &Description) -> bool {
            d.name == "PathMatch" || d.children.iter().any(find)
        }
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let _ = rows_in(&mut tx, text, &Params::new()).unwrap();
        let d = explain(text, &mut tx, &session(), &Params::new()).unwrap();
        find(&d)
    };
    assert!(matcher("MATCH (a)->+->+() RETURN a"));
    assert!(matcher("MATCH (a)-[:R]->{1,2}-[:R]->{0,1}() RETURN a"));
    assert!(!matcher("MATCH (a)->+(b)->+() RETURN a"));
    assert!(!matcher("MATCH (a)-[e]->+->+() RETURN a"));
    assert!(!matcher("MATCH (a)->{2}->+() RETURN a"));
    assert!(!matcher("MATCH (a) WHERE EXISTS { (a)->+->+() } RETURN a"));
    let body = |b: &str| matcher(&format!("MATCH (a) WHERE EXISTS {{ {b} }} RETURN a"));
    assert!(!body("MATCH (a)->+->+() RETURN 1 AS x"));
    assert!(!body("MATCH (a)->+->+(b) FILTER b.k = 3 RETURN DISTINCT b"));
    // These count the rows.
    assert!(body("MATCH (a)->+->+() RETURN COUNT(*) AS n"));
    assert!(body("MATCH (a)->+->+() RETURN 1 AS x OFFSET 4"));
    assert!(body(
        "MATCH (a)->+->+() RETURN 1 AS x NEXT RETURN COUNT(*) AS n"
    ));
    assert!(matcher(
        "MATCH (a) WHERE EXISTS { SHORTEST 2 PATHS (a)->+->+() } RETURN a"
    ));
}
