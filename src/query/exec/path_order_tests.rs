//! Path patterns whose conditions read each other's variables inside a
//! quantifier, a union or `?` (rmp #627). Without a selector a condition has
//! one meaning, whichever path pattern is matched first. The answers are
//! worked out by hand, on the path 1, 2, 3 unless a test says otherwise.

use super::path_join_tests::check_on;
use super::tests::support::{rows_in, session};
use crate::query::exec::{Params, explain};
use crate::query::plan::Description;
use crate::tx::Isolation;
use crate::tx::tests::db;

const PATH: &str = "INSERT (a {k: 1})-[:R]->(b {k: 2})-[:R]->(c {k: 3})";

/// Runs each case, a prefix, path patterns, what follows and the rows, with
/// its path patterns in every order.
fn in_every_order(graph: &str, cases: &[(&str, &[&str], &str, &str)]) {
    fn orders(rest: &[&str]) -> Vec<Vec<String>> {
        if rest.is_empty() {
            return vec![Vec::new()];
        }
        let mut out = Vec::new();
        for i in 0..rest.len() {
            let mut others = rest.to_vec();
            let first = others.remove(i);
            for mut o in orders(&others) {
                o.insert(0, first.to_string());
                out.push(o);
            }
        }
        out
    }
    let mut texts: Vec<(String, &str)> = Vec::new();
    for (before, patterns, after, want) in cases {
        for o in orders(patterns) {
            texts.push((format!("{before} {} {after}", o.join(", ")), *want));
        }
    }
    let texts: Vec<(&str, &str)> = texts.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check_on(graph, &texts);
}

/// The statement of seed `4AB611206C27203E:2376DA6F979C678C`.
#[test]
fn the_statement_of_the_seed_has_a_row() {
    check_on(
        "INSERT (:T)",
        &[(
            "OPTIONAL MATCH (n1)<-[ WHERE n3]->{2}(), () (( {b: n3, i: n1})-[]->())+ (n3) \
             RETURN n1, n3",
            "NULL, NULL",
        )],
    );
}

#[test]
fn iterations_read_each_other() {
    let p = "(a)((x)-[]->(y) WHERE y.k <= d.k){1,2}(b)";
    let q = "(c)((u)-[]->(v) WHERE v.k > a.k){1,2}(d)";
    let all = "RETURN a.k, b.k, c.k, d.k";
    in_every_order(
        PATH,
        &[
            (
                "MATCH REPEATABLE ELEMENTS",
                &[p, q],
                all,
                "1, 2, 1, 2; 1, 2, 1, 3; 1, 2, 2, 3; 1, 3, 1, 3; 1, 3, 2, 3; 2, 3, 2, 3",
            ),
            // No edge twice.
            ("MATCH", &[p, q], all, "1, 2, 2, 3"),
            // Found from its last node.
            (
                "MATCH (b {k: 3}) MATCH REPEATABLE ELEMENTS",
                &[
                    "(a)((x)-[]->(y) WHERE x.k <= c.k){1,2}(b)",
                    "(c)((u)-[]->(v) WHERE v.k > a.k){1}(d)",
                ],
                "RETURN a.k, c.k",
                "1, 2; 2, 2",
            ),
            // A subquery reads the other variable.
            (
                "MATCH",
                &[
                    "(a)((x)-[]->(y) WHERE EXISTS { (y)-[]->({k: d.k}) }){1}(b)",
                    "(c)((u)-[]->(v) WHERE u.k > a.k){1}(d)",
                ],
                all,
                "1, 2, 2, 3",
            ),
            (
                "MATCH (a) OPTIONAL MATCH REPEATABLE ELEMENTS",
                &[
                    "(a)((x)-[]->(y) WHERE y.k = d.k){1,2}(b)",
                    "(c)((u)-[]->(v) WHERE v.k = b.k){1}(d)",
                ],
                "RETURN a.k, b.k, c.k",
                "1, 2, 1; 2, 3, 2; 3, NULL, NULL",
            ),
        ],
    );
    check_on(
        PATH,
        &[(
            "MATCH (a) WHERE EXISTS { MATCH REPEATABLE ELEMENTS \
             (a)((x)-[]->(y) WHERE y.k = d.k){1}(b), (c)((u)-[]->(v) WHERE v.k = b.k){1}(d) } \
             RETURN a.k",
            "1; 2",
        )],
    );
}

#[test]
fn unions_and_questioned_paths_read_each_other() {
    let q = "(c)((u)-[]->(v) WHERE u.k >= x.k){1}(d)";
    let all = "RETURN x.k, y.k, c.k, d.k";
    let walks = "MATCH REPEATABLE ELEMENTS";
    in_every_order(
        PATH,
        &[
            (
                walks,
                &["((x WHERE x.k < c.k)-[]->(y) | (x)-[:S]->(y))", q],
                all,
                "1, 2, 2, 3",
            ),
            // One match for both operands: the second one has no condition.
            (
                walks,
                &["((x WHERE x.k < c.k)-[]->(y) | (x)-[]->(y))", q],
                all,
                "1, 2, 1, 2; 1, 2, 2, 3; 2, 3, 2, 3",
            ),
            // A match for each operand.
            (
                walks,
                &["((x WHERE x.k < c.k)-[]->(y) |+| (x)-[]->(y))", q],
                all,
                "1, 2, 1, 2; 1, 2, 2, 3; 1, 2, 2, 3; 2, 3, 2, 3",
            ),
            // Each operand has a condition that is true of other rows: of the
            // path 1, 2, 3 and the end node 2, one for each edge.
            (
                walks,
                &[
                    "(a)(((x)-[]->(y) WHERE y.k <= d.k) | ((x)-[]->(y) WHERE x.k >= d.k)){1,2}(b)",
                    "(c)((u)-[]->(v) WHERE v.k > a.k){1}(d)",
                ],
                "RETURN COUNT(*)",
                "5",
            ),
            (
                walks,
                &[
                    "(a)((x)-[]->(y) WHERE y.k = d.k)?(b)",
                    "(c)((u)-[]->(v) WHERE v.k > a.k){1}(d)",
                ],
                "RETURN a.k, b.k, c.k, d.k",
                "1, 1, 1, 2; 1, 1, 2, 3; 1, 2, 1, 2; 2, 2, 2, 3; 2, 3, 2, 3",
            ),
        ],
    );
}

/// Each of three reads the next one.
#[test]
fn three_path_patterns_read_each_other_in_a_circle() {
    in_every_order(
        PATH,
        &[(
            "MATCH REPEATABLE ELEMENTS",
            &[
                "(a)((x)-[]->(y) WHERE y.k = d.k){1}(b)",
                "(c)((u)-[]->(v) WHERE v.k <= f.k){1}(d)",
                "(e)((p)-[]->(q) WHERE p.k >= a.k){1}(f)",
            ],
            "RETURN a.k, c.k, e.k",
            "1, 1, 1; 1, 1, 2; 2, 2, 2",
        )],
    );
}

/// A loop at 1 and an undirected edge between 1 and 2, crossed either way.
#[test]
fn loops_and_undirected_edges_are_found_again() {
    in_every_order(
        "INSERT (n {k: 1})-[:R]->(n), (n)~[:U]~(m {k: 2})",
        &[(
            // The trails 1 1, 1 2, 2 1, 1 1 2 and 2 1 1, with 2, 1, 2, 1 and 2
            // edges of the second.
            "MATCH REPEATABLE ELEMENTS",
            &[
                "TRAIL (a)((x)-[]-(y) WHERE y.k <= d.k){1,2}(b)",
                "(c)((u)-[]-(v) WHERE v.k <= b.k){1}(d)",
            ],
            "RETURN COUNT(*)",
            "8",
        )],
    );
}

/// A selection is made for each value it reads; two cannot wait for each
/// other.
#[test]
fn a_selection_waits_for_the_others() {
    in_every_order(
        PATH,
        &[
            (
                "MATCH REPEATABLE ELEMENTS",
                &[
                    "p = ANY SHORTEST (c WHERE c.k = a.k)-[]->+(d {k: 3})",
                    "(a)((x)-[]->(y) WHERE y.k <= d.k){1}(b)",
                ],
                "RETURN a.k, b.k, d.k, PATH_LENGTH(p)",
                "1, 2, 3, 2; 2, 3, 3, 1",
            ),
            // `ALL` selects nothing.
            (
                "MATCH REPEATABLE ELEMENTS",
                &[
                    "ALL (a)-[]->(b WHERE b.k = d.k)",
                    "ALL (c WHERE c.k = a.k)-[]->(d)",
                ],
                "RETURN a.k, d.k",
                "1, 2; 2, 3",
            ),
            (
                "MATCH",
                &[
                    "ANY (a)-[]->(b WHERE b.k = c.k)",
                    "ANY (c WHERE c.k > a.k)-[]->(d)",
                ],
                "RETURN COUNT(*)",
                "!42000",
            ),
        ],
    );
    // The end node `v` of the last one is bound without it: before, by a path
    // pattern without a selector, or by a selection that reads nothing.
    let a = "ANY (a WHERE a.k <= v.k)-[]->(b)";
    let c = "ANY (c WHERE c.k = a.k)-[]->(v)";
    in_every_order(
        PATH,
        &[
            (
                "MATCH (v {k: 2}) MATCH REPEATABLE ELEMENTS",
                &[a, c],
                "RETURN a.k, c.k",
                "1, 1",
            ),
            (
                "MATCH REPEATABLE ELEMENTS",
                &[a, c, "(v {k: 2})"],
                "RETURN a.k, c.k",
                "1, 1",
            ),
            (
                "MATCH REPEATABLE ELEMENTS",
                &[a, c, "((v {k: 2})-[]->() | (v {k: 2})<-[]-())"],
                "RETURN a.k, c.k",
                "1, 1; 1, 1",
            ),
            (
                "MATCH REPEATABLE ELEMENTS",
                &[a, c, "ANY (z)-[]->(v)"],
                "RETURN a.k, v.k",
                "1, 2; 2, 3",
            ),
        ],
    );
    let (_d, e) = db();
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let text = "MATCH ANY (a)-[]->(b WHERE b.k = c.k), ANY (c WHERE c.k > a.k)-[]->(d) RETURN a";
    let err = rows_in(&mut tx, text, &Params::new())
        .unwrap_err()
        .to_string();
    assert!(err.contains("one of them reads 'c'"), "{err}");
}

/// The names of one node count apart: `x` is known when a path pattern that
/// declares it is matched, not when its node is, as `a`.
#[test]
fn a_second_name_of_a_node_is_known_with_its_path_pattern() {
    let refused = "RETURN COUNT(*)";
    let all = "RETURN a.k, x.k, b.k, d.k";
    let walks = "MATCH REPEATABLE ELEMENTS";
    let x = "ANY (a) ((x WHERE d.k > 0)-[]->(b))";
    let a = "ANY (a WHERE x.k > 0)-[]->(d)";
    let c = "ANY (c WHERE c.k >= x.k)-[]->(d)";
    in_every_order(
        PATH,
        &[
            (walks, &[x, a], refused, "!42000"),
            ("MATCH", &[x, a], refused, "!42000"),
            ("MATCH (a) MATCH", &[x, a], refused, "!42000"),
            (walks, &[x, a, "(a)-[]->()"], refused, "!42000"),
            // Matched by the path matcher.
            (
                walks,
                &["ANY (a) ((x WHERE d.k > 0)-[]->(b) | (x)-[:S]->(b))", a],
                refused,
                "!42000",
            ),
            (
                "MATCH",
                &[
                    "ANY SHORTEST SIMPLE (n2:B) ((n3 WHERE (n8 <> n4)) ~[:R]~ ()) (n4)",
                    "p9 = SHORTEST 2 GROUPS (n2 {i: 0}) <- (n6 {i: (-1)}) <-[e7 {i: 1}]- \
                     (n8 WHERE (n3.i < n3.i))",
                ],
                refused,
                "!42000",
            ),
            // The first reads nothing.
            (
                walks,
                &["ANY (a) ((x)-[]->(b))", "ANY (a WHERE x.k = 1)-[]->(d)"],
                all,
                "1, 1, 2, 2",
            ),
            // `x` is known without the first.
            (walks, &[x, a, "(x)-[]->()"], all, "1, 1, 2, 2; 2, 2, 3, 3"),
            (
                "MATCH (x) MATCH REPEATABLE ELEMENTS",
                &[x, a],
                all,
                "1, 1, 2, 2; 2, 2, 3, 3",
            ),
            // The third gives `x` to the second, which the first waits for.
            (
                walks,
                &[
                    "ANY (x WHERE c.k > 0)-[]->(b)",
                    c,
                    "ANY (a) ((x)-[]->())",
                    "(a {k: 1})-[]->()",
                ],
                "RETURN x.k, b.k, c.k, d.k",
                "1, 2, 1, 2; 1, 2, 2, 3",
            ),
            (
                walks,
                &[
                    "ANY (x WHERE c.k > 0)-[]->(b)",
                    c,
                    "(a) ((x)-[]->())",
                    "ANY (a {k: 1})-[]->()",
                ],
                "RETURN x.k, b.k, c.k, d.k",
                "1, 2, 1, 2; 1, 2, 2, 3",
            ),
        ],
    );
}

/// A selection that declares every name it reads comes first, also when another
/// one gave its node the slot of another name.
#[test]
fn a_selection_that_declares_what_it_reads_comes_first() {
    let walks = "MATCH REPEATABLE ELEMENTS";
    in_every_order(
        PATH,
        &[
            (
                walks,
                &[
                    "SHORTEST 2 GROUPS (a WHERE a.k <= x.k)",
                    "ANY 2 (n) ((a WHERE a.k > 1) (x))",
                ],
                "RETURN a.k, x.k, n.k",
                "2, 2, 2; 3, 3, 3",
            ),
            (
                walks,
                &[
                    "ANY SHORTEST (x) ( WHERE n.k > 1)",
                    "SHORTEST 2 (n) (x WHERE x.k < 3)",
                ],
                "RETURN x.k, n.k",
                "2, 2",
            ),
            (
                walks,
                &["ANY 2 (a WHERE b.k > 1)", "ANY 2 (b WHERE a.k < 3) (a)"],
                "RETURN a.k, b.k",
                "2, 2",
            ),
            (
                walks,
                &[
                    "ANY (a WHERE x.k > 1)-[]->(b)",
                    "ANY (n) ((a WHERE n.k > 0) ((x)-[]->()))",
                ],
                "RETURN a.k, x.k, b.k",
                "2, 2, 3",
            ),
        ],
    );
    // As the generated tests drew them.
    let (_d, e) = db();
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    for (one, two, keep, ordered) in [
        (
            "SHORTEST 2 GROUPS (n5 WHERE n7)",
            "ANY 2 (n4) ((n5 WHERE n5) (n7))",
            "",
            true,
        ),
        (
            "ANY SHORTEST (n7) ( WHERE n10)",
            "SHORTEST 2 (n10) (n7 WHERE n7)",
            "",
            true,
        ),
        ("ANY 2 (n2 WHERE n3)", "ANY 2 (n3 WHERE n2) (n2)", "", true),
        (
            "ANY 2 TRAIL -/(R | R)>/-> () <~[e1]~ (n2:B WHERE (n2 <> n3))",
            "ANY 2 WALK (n3 WHERE (n3 <> n2)) (n2:A) ~[e5:!S]~ (n3:A)",
            "",
            true,
        ),
        // Here each reads a name that only the other declares.
        (
            "(n3 WHERE n4) (n2)",
            "(n3) (n4 WHERE n2)",
            "KEEP SHORTEST 2 PATH GROUPS",
            false,
        ),
        (
            "SHORTEST 2 (n3 WHERE n9) (n2)",
            "SHORTEST 1 (n3) (n9 WHERE n2)",
            "",
            false,
        ),
    ] {
        for (a, b) in [(one, two), (two, one)] {
            for clause in ["MATCH", "OPTIONAL MATCH"] {
                let text = format!("{clause} REPEATABLE ELEMENTS {a}, {b} {keep} RETURN 1 AS x");
                match explain(&text, &mut tx, &session(), &Params::new()) {
                    Ok(_) => assert!(ordered, "{text}"),
                    Err(e) => {
                        let e = e.to_string();
                        assert!(!ordered && e.contains("read each other's"), "{text}: {e}");
                    }
                }
            }
        }
    }
}

/// Only what has no order is matched without its conditions.
#[test]
fn an_order_is_used_where_there_is_one() {
    fn find(d: &Description) -> bool {
        d.name == "PathCheck" || d.children.iter().any(find)
    }
    let (_d, e) = db();
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut checks = |q: &str| {
        let text = format!("MATCH (a)((x)-[]->(y) WHERE y.k = d.k){{1,2}}(b), {q} RETURN a");
        find(&explain(&text, &mut tx, &session(), &Params::new()).unwrap())
    };
    assert!(checks("(c)((u)-[]->(v) WHERE v.k > a.k){1,2}(d)"));
    assert!(!checks("(c)((u)-[]->(v) WHERE v.k > u.k){1,2}(d)"));
    assert!(!checks("(c)-[]->(d WHERE d.k > a.k)"));
}
