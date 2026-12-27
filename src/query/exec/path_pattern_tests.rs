//! Acceptance tests of the path patterns of rmp #570 to #574, #578, #579 and
//! of `CARDINALITY` of a path (rmp #496). `test_support::oracle` judges the
//! same constructs on generated patterns.

use super::tests::support::{error, rows};
use crate::storage::engine::Engine;
use crate::tx::tests::db;
use crate::types::Value;

/// The rows of `text` as text, sorted.
fn bag(e: &Engine, text: &str) -> Vec<String> {
    let mut out: Vec<String> = rows(e, text).iter().map(|r| format!("{r:?}")).collect();
    out.sort();
    out
}

/// The rows of integers of `text`, sorted; -1 for NULL.
fn ints(e: &Engine, text: &str) -> Vec<Vec<i64>> {
    let int = |v: &Value| match v {
        Value::Int(i) => *i,
        Value::Null => -1,
        v => panic!("{text}: {v:?}"),
    };
    let mut out: Vec<Vec<i64>> = (rows(e, text).iter())
        .map(|r| r.iter().map(int).collect())
        .collect();
    out.sort();
    out
}

fn count(e: &Engine, matched: &str) -> i64 {
    ints(e, &format!("{matched} RETURN COUNT(*) AS n"))[0][0]
}

fn refused(e: &Engine, text: &str, code: &str) {
    assert_eq!(error(e, text).code(), code, "{text}");
}

#[test]
fn an_optional_path_pattern_binds_null_or_one_edge() {
    let (_d, e) = db();
    rows(&e, "INSERT (:N {k: 1})-[:L {w: 7}]->(:N {k: 2})");
    let m = "MATCH (a) (-[e]->(b))? (c)";
    assert_eq!(
        ints(&e, &format!("{m} RETURN a.k AS a, e.w AS e, c.k AS c")),
        [[1, -1, 1], [1, 7, 2], [2, -1, 2]]
    );
    // An aggregate over the rows, not over a group.
    assert_eq!(ints(&e, &format!("{m} RETURN COUNT(e) AS n")), [[1]]);
}

#[test]
fn a_variable_of_a_nested_quantifier_is_a_list_of_lists() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:N {k: 1})-[:L]->(:N {k: 2})-[:L]->(:N {k: 3})-[:L]->(:N {k: 4})-[:L]->(:N {k: 5})",
    );
    let m = "MATCH (a) ((x)-[e:L]->{1,2}(y)){2} (b)";
    // 3 edges are 1 + 2 or 2 + 1.
    assert_eq!(
        ints(&e, &format!("{m} RETURN a.k AS a, b.k AS b")),
        [
            [1, 3],
            [1, 4],
            [1, 4],
            [1, 5],
            [2, 4],
            [2, 5],
            [2, 5],
            [3, 5]
        ]
    );
    let r = rows(&e, &format!("{m} WHERE a.k = 1 AND b.k = 5 RETURN e, x"));
    let [Value::List(edges), Value::List(starts)] = r[0].as_slice() else {
        panic!("{r:?}")
    };
    assert_eq!((edges.len(), starts.len()), (2, 2));
    for part in edges.iter() {
        assert!(
            matches!(part, Value::List(l) if l.len() == 2 && matches!(l[0], Value::Edge(_))),
            "{part:?}"
        );
    }
    assert!(matches!(starts[0], Value::Node(_)));
}

#[test]
fn path_and_match_modes_bound_what_a_path_repeats() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (a:N {k: 1})-[:L]->(b:N {k: 2})-[:L]->(c:N {k: 3}), (c)-[:L]->(a)",
    );
    for (mode, n) in [("TRAIL", 3), ("SIMPLE", 3), ("ACYCLIC", 2)] {
        let m = format!("MATCH {mode} (a {{k: 1}})-[]->+(b)");
        assert_eq!(count(&e, &m), n, "{m}");
    }
    let m = "MATCH REPEATABLE ELEMENTS WALK (a {k: 1})-[]->{1,5}(b)";
    assert_eq!(count(&e, m), 5);
    for (mode, n) in [("REPEATABLE ELEMENTS", 9), ("DIFFERENT EDGES", 6)] {
        let m = format!("MATCH {mode} (a)-[e]->(b), (c)-[f]->(d)");
        assert_eq!(count(&e, &m), n, "{m}");
    }
    refused(
        &e,
        "MATCH REPEATABLE ELEMENTS (a)-[]->*(b) RETURN a",
        "42000",
    );
    let kept = bag(&e, "MATCH p = (a)-[]->+(b) KEEP ANY SHORTEST RETURN p");
    assert_eq!(kept.len(), 9);
    assert_eq!(
        kept,
        bag(&e, "MATCH p = ANY SHORTEST (a)-[]->+(b) RETURN p")
    );
}

#[test]
fn a_trail_repeats_no_edge_across_its_steps() {
    let (_d, e) = db();
    // Two undirected self-loops: a trail has at most two edges.
    rows(&e, "INSERT (n:N {k: 1}), (n)~[:S]~(n), (n)~[:R]~(n)");
    let mut wrong = Vec::new();
    for (path, n) in [
        ("~[]~{2,} ~[]~ (n)", 0),
        ("~[]~{2,} ~[]~ ()", 0),
        ("(m) ~[]~{2,} (o) ~[]~ (n)", 0),
        ("(m) ~[x]~{2,} (o) ~[y]~ (n)", 0),
        ("~[]~ ~[]~{2,} (n)", 0),
        ("~[]~{2} ~[]~ (n)", 0),
        ("~[]~{1} ~[]~ ~[]~ (n)", 0),
        ("~[]~ ~[]~{1} ~[]~ (n)", 0),
        ("~[]~{1,} ~[]~ (n)", 2),
        ("~[]~{1,} ~[]~{1,} (n)", 2),
        ("~[]~ ~[]~ (n)", 2),
        ("~[]~{2,} (n)", 2),
        ("-[]-{2,} -[]- (n)", 0),
    ] {
        for rules in ["DIFFERENT EDGES", "REPEATABLE ELEMENTS TRAIL", "TRAIL"] {
            let m = format!("MATCH {rules} {path}");
            let got = count(&e, &m);
            let kept = rows(&e, &format!("{m} RETURN 1 AS one")).len() as i64;
            if (got, kept) != (n, n) {
                wrong.push(format!("{m}: {got} and {kept} instead of {n}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_union_of_path_patterns_merges_equal_matches() {
    let (_d, e) = db();
    rows(&e, "INSERT (:N {k: 1})-[:X {w: 1}]->(:N {k: 2})");
    for (op, n) in [("|", 1), ("|+|", 2)] {
        let m = format!("MATCH (a)-[:X]->(b) {op} (a)-[:X]->(b)");
        assert_eq!(count(&e, &m), n, "{m}");
    }
    // Operands of two alternations differ, also with one index in each.
    let step = |op: &str| format!("(-[:X]-> {op} -[:Y]->)?");
    for (first, second, n) in [("|+|", "|+|", 2), ("|", "|+|", 2), ("|", "|", 1)] {
        let m = format!(
            "MATCH (a {{k: 1}}) {} {} (b {{k: 2}})",
            step(first),
            step(second)
        );
        assert_eq!(count(&e, &m), n, "{m}");
    }
    rows(
        &e,
        "MATCH (a {k: 1}), (b {k: 2}) INSERT (a)-[:Y {w: 2}]->(b)",
    );
    let either = "MATCH ((a)-[e:X]->(b) | (a)-[f:Y]->(b))";
    assert_eq!(
        ints(&e, &format!("{either} RETURN e.w AS e, f.w AS f")),
        [[-1, 2], [1, -1]]
    );
    refused(&e, &format!("{either}, (c)-[e]->(d) RETURN a"), "42000");
}

/// `MATCH (a) (-[:X]->{1,3} | -[:Y]->) (b)` has the matches that the walks of
/// the graph give: one for each trail of one to three edges `X` and one for
/// each edge `Y`. No walk is in both operands, so `|+|` gives the same.
#[test]
fn a_union_takes_an_operand_of_variable_length() {
    let (_d, e) = db();
    // X: 1→2→3→1, 1→3, 2→2. Y: 1→2, 3→3.
    let x = [(1, 2), (2, 3), (3, 1), (1, 3), (2, 2)];
    let y = [(1, 2), (3, 3)];
    rows(&e, "INSERT (:N {k: 1}), (:N {k: 2}), (:N {k: 3})");
    for (label, edges) in [("X", &x[..]), ("Y", &y[..])] {
        for (a, b) in edges {
            rows(
                &e,
                &format!("MATCH (a {{k: {a}}}), (b {{k: {b}}}) INSERT (a)-[:{label}]->(b)"),
            );
        }
    }
    let mut want: Vec<Vec<i64>> = y.iter().map(|(a, b)| vec![*a, *b, 1]).collect();
    let mut trails: Vec<Vec<usize>> = (0..x.len()).map(|i| vec![i]).collect();
    for n in 1..=3 {
        want.extend(
            trails
                .iter()
                .map(|t| vec![x[t[0]].0, x[t[n - 1]].1, n as i64]),
        );
        trails = (trails.iter())
            .flat_map(|t| {
                (0..x.len())
                    .filter(|i| x[*i].0 == x[t[n - 1]].1 && !t.contains(i))
                    .map(|i| [&t[..], &[i]].concat())
            })
            .collect();
    }
    want.sort_unstable();
    let got = |op: &str| {
        let text = format!(
            "MATCH p = (a) (-[:X]->{{1,3}} {op} -[:Y]->) (b) \
             RETURN a.k AS a, b.k AS b, PATH_LENGTH(p) AS n"
        );
        let mut rows = ints(&e, &text);
        rows.sort_unstable();
        rows
    };
    assert_eq!(got("|"), want);
    assert_eq!(got("|+|"), want);
}

#[test]
fn a_condition_inside_a_path_pattern_chooses_its_matches() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:N {w: 1})-[:L]->(:N {w: 2})-[:L]->(:N {w: 3})-[:L]->(:N {w: 2})",
    );
    // 1-2, 2-3 and 1-2-3.
    let m = "MATCH ((x)-[]->(y) WHERE x.w < y.w)+";
    assert_eq!(count(&e, m), 3);
    let r = rows(
        &e,
        "MATCH (s) (q = (x)-[e]->(y)){2} (t) RETURN q ORDER BY s.w LIMIT 1",
    );
    let Value::List(q) = &r[0][0] else {
        panic!("{r:?}")
    };
    assert_eq!(q.len(), 2);
    assert!(q.iter().all(|p| matches!(p, Value::Path(_))), "{q:?}");
    // Two matches, 1-2-3 and 2-3-2, of two paths each.
    assert_eq!(
        ints(
            &e,
            "MATCH (s) (q = (x)-[e]->(y)){2} (t) FOR p IN q RETURN PATH_LENGTH(p) AS n"
        ),
        [[1], [1], [1], [1]]
    );
    assert_eq!(
        bag(
            &e,
            "MATCH (a)-[e WHERE a.w < b.w]->(b) RETURN a.w AS a, b.w AS b"
        ),
        bag(
            &e,
            "MATCH (a)-[e]->(b) WHERE a.w < b.w RETURN a.w AS a, b.w AS b"
        )
    );
}

/// The search among the paths that satisfy the condition, not a condition on
/// the shortest path.
#[test]
fn a_selector_chooses_among_the_paths_that_satisfy_the_condition() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (s:N {k: 1})-[:L {w: 9}]->(t:N {k: 3}), (s)-[:L {w: 1}]->(:N {k: 2})-[:L {w: 1}]->(t)",
    );
    for cond in ["SUM(e.w) < 5", "COUNT(e) = 2"] {
        let q = format!(
            "MATCH p = ANY SHORTEST ((s {{k: 1}})-[e]->{{1,3}}(t {{k: 3}}) WHERE {cond}) \
             RETURN PATH_LENGTH(p) AS n"
        );
        assert_eq!(ints(&e, &q), [[2]], "{q}");
    }
}

#[test]
fn a_path_pattern_may_start_with_an_edge_and_join_nodes() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:P {x: 1, k: 1})-[:L {w: 1}]->(:P {x: 2, k: 2})-[:L {w: 2}]->(:Q {x: 1, k: 3})",
    );
    assert_eq!(
        ints(&e, "MATCH (a:P)(b {x: 1}) RETURN a.k AS a, b.k AS b"),
        [[1, 1]]
    );
    assert_eq!(count(&e, "MATCH (a)(b) WHERE NOT SAME(a, b)"), 0);
    assert_eq!(ints(&e, "MATCH -[e]-> RETURN e.w AS w"), [[1], [2]]);
    let two = "RETURN a.k AS a, e.w AS e, f.w AS f, c.k AS c";
    for m in ["(a)-[e]->-[f]->(c)", "(a)-[e]->()-[f]->(c)"] {
        assert_eq!(ints(&e, &format!("MATCH {m} {two}")), [[1, 1, 2, 3]], "{m}");
    }
}

#[test]
fn a_direction_matches_the_edges_of_its_kinds() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (a:N {k: 1})~[:T {w: 1}]~(b:N {k: 2}), (a)-[:T {w: 2}]->(b)",
    );
    for (step, want) in [
        ("~[e]~", vec![1]),
        ("-[e]->", vec![2]),
        ("<-[e]-", vec![]),
        ("-[e]-", vec![1, 2]),
        ("<-[e]->", vec![2]),
        ("~[e]~>", vec![1, 2]),
        ("<~[e]~", vec![1]),
    ] {
        let q = format!("MATCH (a {{k: 1}}){step}(b {{k: 2}}) RETURN e.w AS w");
        let got: Vec<i64> = ints(&e, &q).into_iter().flatten().collect();
        assert_eq!(got, want, "{q}");
    }
    assert_eq!(count(&e, "MATCH (b {k: 2})~[]~(a {k: 1})"), 1);
    assert_eq!(
        rows(
            &e,
            "MATCH (a {k: 1})-[e]-(b) RETURN e IS DIRECTED AS d, a IS SOURCE OF e AS s ORDER BY e.w"
        ),
        [false, true].map(|b| [Value::Bool(b), Value::Bool(b)])
    );
    rows(&e, "MATCH (a {k: 1}) INSERT (a)~[:LOOP]~(a)");
    assert_eq!(count(&e, "MATCH (a)~[:LOOP]~(b)"), 1);
    assert_eq!(count(&e, "MATCH (a)-[:LOOP]-(b)"), 1);
}

/// Every form without brackets has the matches of its full form.
#[test]
fn a_short_path_pattern_has_the_matches_of_its_full_form() {
    // The directions: before and after the brackets, and the abbreviation.
    const WAYS: [(&str, &str, &str); 7] = [
        ("<-", "-", "<-"),
        ("~", "~", "~"),
        ("-", "->", "->"),
        ("<~", "~", "<~"),
        ("~", "~>", "~>"),
        ("<-", "->", "<->"),
        ("-", "-", "-"),
    ];
    // Each override around a label, by the direction it stands for.
    const TURNS: [(&str, &str); 7] = [
        ("<", ""),
        ("~", ""),
        ("", ">"),
        ("<~", ""),
        ("~", ">"),
        ("<", ">"),
        ("-", ""),
    ];
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (a:N {k: 1})-[:KNOWS]->(b:N {k: 2})-[:KNOWS]->(c:N {k: 3}), \
         (a)-[:LIKES]->(c), (c)-[:LIKES]->(a), (b)~[:KNOWS]~(c), (c)~[:LIKES]~(a), (b)-[:HATES]->(b)",
    );
    let same = |short: &str, full: &str| {
        let [x, y] = [short, full].map(|p| bag(&e, &format!("MATCH p = (a){p}(b) RETURN p")));
        assert_eq!(x, y, "{short} and {full}");
        assert!(!x.is_empty(), "{short}");
    };
    for (open, close, short) in WAYS {
        let edge = |of: &str| format!("{open}[{of}]{close}");
        same(short, &edge(""));
        same(&format!("{open}/KNOWS/{close}"), &edge(":KNOWS"));
        same(&format!("{open}/!KNOWS/{close}"), &edge(":!KNOWS"));
        same(
            &format!("{open}/KNOWS|LIKES/{close}"),
            &edge(":KNOWS|LIKES"),
        );
        same(
            &format!("{open}/KNOWS{{1,2}}|LIKES/{close}"),
            &format!("({}{{1,2}} | {})", edge(":KNOWS"), edge(":LIKES")),
        );
        same(
            &format!("{open}/KNOWS LIKES/{close}"),
            &format!("({}{})", edge(":KNOWS"), edge(":LIKES")),
        );
        for ((before, after), (l, r, _)) in TURNS.into_iter().zip(WAYS) {
            same(
                &format!("{open}/{before}KNOWS{after}/{close}"),
                &format!("{l}[:KNOWS]{r}"),
            );
        }
    }
}

#[test]
fn the_cardinality_of_a_path_counts_its_nodes_and_edges() {
    let (_d, e) = db();
    rows(&e, "INSERT (:N {k: 1})-[:L]->(:N {k: 2})-[:L]->(:N {k: 3})");
    let q = "MATCH p = (a {k: 1})-[]->*(b) RETURN CARDINALITY(p) AS n";
    assert_eq!(ints(&e, q), [[1], [3], [5]]);
    let q = "OPTIONAL MATCH p = (a {k: 9})-[]->(b) RETURN CARDINALITY(p) AS n";
    assert_eq!(ints(&e, q), [[-1]]);
    refused(&e, "MATCH p = (a)-[]->(b) RETURN SIZE(p) AS n", "22G03");
}

#[test]
fn a_trail_of_three_edges_needs_three_edges() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (n0 {uid: 0}), (n1 {uid: 1}), (n1)-[:R {uid: 100}]->(n0), (n0)~[:R {uid: 102}]~(n0)",
    );
    let mut wrong = Vec::new();
    let mut check = |m: String, n: usize| {
        let got = rows(&e, &format!("{m} RETURN e1")).len();
        if got != n {
            wrong.push(format!("{m}: {got} instead of {n}"));
        }
    };
    for last in ["-[]-", "-[]->", "<-[]-"] {
        let path = format!("~[e1]~>{{2}} {last}");
        check(format!("MATCH {path}"), 0);
        for mode in ["TRAIL", "ACYCLIC", "SIMPLE"] {
            check(format!("MATCH REPEATABLE ELEMENTS {path} KEEP {mode}"), 0);
            check(format!("MATCH REPEATABLE ELEMENTS {mode} {path}"), 0);
        }
    }
    // Walks do repeat an edge, and two edges make a trail of two.
    check("MATCH REPEATABLE ELEMENTS ~[e1]~>{2} -[]-".into(), 4);
    check("MATCH REPEATABLE ELEMENTS TRAIL ~[e1]~>{2}".into(), 1);
    check("MATCH REPEATABLE ELEMENTS TRAIL ~[e1]~>{1} -[]-".into(), 2);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Counts the rows of each path under TRAIL, as a prefix and as `KEEP`, and
/// under DIFFERENT EDGES, which means the same for one path pattern.
fn check_trails(e: &Engine, cases: &[(&str, i64)]) {
    let mut wrong = Vec::new();
    for (path, n) in cases {
        for m in [
            format!("MATCH REPEATABLE ELEMENTS TRAIL {path}"),
            format!("MATCH REPEATABLE ELEMENTS {path} KEEP TRAIL"),
            format!("MATCH DIFFERENT EDGES {path}"),
        ] {
            let got = count(e, &m);
            if got != *n {
                wrong.push(format!("{m}: {got} instead of {n}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The graph of the test above without its undirected self-loop: a trail has
/// one edge.
#[test]
fn a_trail_of_two_edges_needs_two_edges() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (n0 {uid: 0}), (n1 {uid: 1}), (n1)-[:R {uid: 100}]->(n0)",
    );
    check_trails(
        &e,
        &[
            // No walk goes on from n0 along the arrow.
            ("~[e1]~>{2} -[]-", 0),
            ("~[e1]~>{1} -[]-", 0),
            ("~[e1]~>{1} <-[]-", 0),
            ("-[e1]-{1} -[]-", 0),
            ("-[e1]-{2} -[]-", 0),
            ("-[e1]-{1,2}", 2),
        ],
    );
}

/// No edge is undirected and none is a self-loop.
#[test]
fn a_trail_repeats_no_directed_edge_after_a_quantified_step() {
    let (_d, e) = db();
    // A cycle of two edges: one walk of each length from each node.
    rows(&e, "INSERT (a:N {k: 1})-[:R]->(:N {k: 2})-[:R]->(a)");
    check_trails(
        &e,
        &[
            ("-[]->{2} -[]->", 0),
            ("<-[]-{2} <-[]-", 0),
            ("-[]->{1,2} -[]->", 2),
            ("-[]->{1,2} -[]->{1,2}", 2),
            ("(a) -[x]->{2} (b) -[y]-> (c)", 0),
            ("((x)-[f]->(y)){2} (z)-[g]->()", 0),
        ],
    );
}

/// The edge pairs behind the first quantified step.
#[test]
fn a_trail_compares_all_the_edges_after_a_quantified_step() {
    let (_d, e) = db();
    rows(&e, "INSERT (a:N {k: 1})-[:R]->(:N {k: 2})-[:R]->(a)");
    check_trails(
        &e,
        &[
            ("-[]->{1} -[]-> -[]->", 0),
            ("-[]-> -[]->{1} -[]->", 0),
            ("-[]->{1} -[]->{1} -[]->{1}", 0),
            ("-[]->{1} -[]-> -[]->{1}", 0),
            ("-[]->{0,1} -[]-> -[]->", 2),
        ],
    );
}

#[test]
fn keep_trail_applies_to_each_path_pattern() {
    let (_d, e) = db();
    rows(&e, "INSERT (a:N {k: 1})-[:R]->(:N {k: 2})-[:R]->(a)");
    // Each path is a trail of two edges; the two may share edges.
    let m = "MATCH REPEATABLE ELEMENTS (a)-[x]->{1,2} -[]->(b), (c)-[y]->{1,2} -[]->(d) \
             KEEP TRAIL";
    assert_eq!(
        ints(
            &e,
            &format!("{m} RETURN a.k AS a, b.k AS b, c.k AS c, d.k AS d")
        ),
        [[1, 1, 1, 1], [1, 1, 2, 2], [2, 2, 1, 1], [2, 2, 2, 2]]
    );
}

/// Two names of one node, one of them bound by a path pattern that is matched
/// later: the match was lost.
#[test]
fn a_node_with_two_names_joins_a_path_pattern_matched_later() {
    let (_d, e) = db();
    rows(&e, "INSERT (:N {k: 1})-[:R]->(:N {k: 2})");
    // [1], [2] and [1, 2].
    let union = "(() |+| -[]->()) (n)";
    for (m, n) in [
        (format!("MATCH {union}, (m) (n)"), 3),
        (format!("MATCH {union}, (n) (m)"), 3),
        (format!("MATCH (m) (n), {union}"), 3),
        (format!("MATCH (n) (m), {union}"), 3),
        // Both names are bound by patterns matched later: 2 by [2] and
        // [1, 2] twice, but not by the edge twice.
        (format!("MATCH {union}, (() |+| -[]->()) (m), (m) (n)"), 4),
        (
            format!("MATCH REPEATABLE ELEMENTS {union}, (() |+| -[]->()) (m), (n) (m)"),
            5,
        ),
        // The first pattern waits for the last one, and the second for it.
        (
            "MATCH REPEATABLE ELEMENTS (() |+| -[]->()) (n WHERE n.k = d.k), \
             ANY SHORTEST (a)-[]->{1,2}(b) (n), ANY SHORTEST (c)-[]->{1,2}(d)"
                .to_owned(),
            2,
        ),
        (format!("MATCH {union}, (m WHERE m.k = 2) (n)"), 2),
        (
            format!("MATCH REPEATABLE ELEMENTS {union}, (m) (n)-[]->()"),
            1,
        ),
        (
            format!("MATCH REPEATABLE ELEMENTS {union}, ANY SHORTEST (a)-[]->{{1,2}}(b) (n)"),
            2,
        ),
        (
            format!("MATCH {union}, ANY SHORTEST (a)-[]->{{1,2}}(b) (n)"),
            1,
        ),
    ] {
        assert_eq!(count(&e, &m), n, "{m}");
    }
    let q = "OPTIONAL MATCH (() |+| -[]->()) (n), (m) (n) RETURN m.k AS m, n.k AS n";
    assert_eq!(ints(&e, q), [[1, 1], [2, 2], [2, 2]]);
}

/// The same with the forms of version 0.1.0: two parentheses that meet in a
/// node, and a path search prefix.
#[test]
fn two_parentheses_meet_in_a_node_that_a_path_search_binds() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:N {k: 4})-[:S]->(b:N {k: 2}), (:N {k: 1})-[:R]->(b)-[:R]->(:N {k: 3})",
    );
    let search = "ANY SHORTEST (a)-[:S]->{1,2}(n)";
    let meet = "((c)-[:R]->(m)) ((n)-[:R]->(d))";
    for m in [
        format!("MATCH {search}, {meet}"),
        format!("MATCH {meet}, {search}"),
        format!("OPTIONAL MATCH {search}, {meet}"),
        format!("OPTIONAL MATCH {meet}, {search}"),
    ] {
        let q = format!("{m} RETURN a.k AS a, c.k AS c, m.k AS m, n.k AS n, d.k AS d");
        assert_eq!(ints(&e, &q), [[4, 1, 2, 2, 3]], "{m}");
    }
}
