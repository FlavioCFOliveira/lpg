//! `OPTIONAL` when its operand gives no row (rmp #633): the incoming row
//! stays as it is, and each variable that the operand declares is NULL, also
//! one that is a second name of a node bound before, as `m` in `(n) (m)`.
//! The answers are worked out by hand, on one small graph.

use super::path_join_tests::check_on;

/// Node 1 with an edge to node 2.
const GRAPH: &str = "INSERT (:A {k: 1})-[:R {w: 1}]->(:B {k: 2})";

/// An operand for each form of `OPTIONAL`. `m` is a second name of the
/// incoming node `n`, and the operand gives one row when `COND` is TRUE and
/// none otherwise.
const FORMS: [&str; 17] = [
    "OPTIONAL MATCH (n) (m) WHERE COND",
    "OPTIONAL MATCH ((n)) (m) WHERE COND",
    "OPTIONAL MATCH (n) ((m)-[:R]->(:B)) WHERE COND",
    "OPTIONAL MATCH (m) (n) WHERE COND",
    "OPTIONAL MATCH (n) (m WHERE COND)",
    "OPTIONAL MATCH p = (n) (m) WHERE COND",
    "OPTIONAL MATCH (n) (m) WHERE COND YIELD m",
    "OPTIONAL MATCH (n) (m), (:B) WHERE COND",
    "OPTIONAL { MATCH (n) (m) WHERE COND }",
    "OPTIONAL { MATCH (:B) WHERE COND MATCH (n) (m) }",
    "OPTIONAL { MATCH (:B) WHERE COND OPTIONAL MATCH (n) (m) }",
    "OPTIONAL { MATCH (n) (m) MATCH (:B) WHERE COND }",
    "OPTIONAL { MATCH (n) (o) MATCH (o) (m) WHERE COND }",
    "OPTIONAL { MATCH (:B) OPTIONAL { MATCH (n) (m) MATCH (:B) WHERE COND } }",
    "OPTIONAL { MATCH (:B) WHERE COND OPTIONAL { MATCH (:B) MATCH (n) (m) } }",
    "OPTIONAL CALL { MATCH (n) (m) WHERE COND RETURN m }",
    "OPTIONAL CALL (n) { OPTIONAL MATCH (n) (m) FILTER COND RETURN m }",
];

/// The clauses before it that bind `n` to node 1: by a pattern, or as a value.
const BEFORE: [&str; 3] = [
    "MATCH (n:A)",
    "MATCH (a:A) LET n = a",
    "MATCH (a:A) FOR n IN [a]",
];

/// Fails with every one of the `FORMS` that, after one of `BEFORE` and before
/// `after`, has another outcome than `want`, or than `none` when it gives no
/// row.
fn check(after: &str, want: &str, none: &str) {
    let mut cases = Vec::new();
    for before in BEFORE {
        for form in FORMS {
            for (cond, want) in [
                ("TRUE", want),
                ("FALSE", none),
                ("NULL", none),
                ("n.k = 9", none),
            ] {
                let form = form.replace("COND", cond);
                cases.push((format!("{before} {form} {after}"), want));
            }
        }
    }
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check_on(GRAPH, &cases);
}

/// What the row holds after it.
#[test]
fn an_optional_without_rows_keeps_the_row_and_adds_nulls() {
    check("RETURN n.k AS n, m.k AS m", "1, 1", "1, NULL");
    check("RETURN DISTINCT n.k AS n, m.k AS m", "1, 1", "1, NULL");
    check("RETURN DISTINCT n.k AS n", "1", "1");
    check(
        "RETURN n IS NULL AS n, m IS NULL AS m",
        "FALSE, FALSE",
        "FALSE, TRUE",
    );
    check("RETURN count(n) AS n, count(m) AS m", "1, 1", "1, 0");
}

/// What a later clause reads through the two variables.
#[test]
fn a_later_clause_reads_the_row_of_an_optional_without_rows() {
    check("MATCH (n)-[:R]->(b) RETURN b.k AS b", "2", "2");
    check("MATCH (m)-[:R]->(b) RETURN b.k AS b", "2", "");
    check(
        "OPTIONAL MATCH (m)-[:R]->(b) RETURN n.k AS n, b.k AS b",
        "1, 2",
        "1, NULL",
    );
}

/// What a later clause sets through the two variables.
#[test]
fn a_later_set_changes_only_the_node_that_is_there() {
    check("SET m.z = 5 ;; MATCH (x:A) RETURN x.z AS z", "5", "NULL");
    check("SET n.z = 5 ;; MATCH (x:A) RETURN x.z AS z", "5", "5");
}

/// What a later clause deletes through the second name.
#[test]
fn a_later_delete_removes_only_the_node_that_is_there() {
    check(
        "DETACH DELETE m ;; MATCH (x) RETURN count(*) AS c",
        "1",
        "2",
    );
}

/// Inside a subquery, whose incoming variables are those outside it, and
/// under several rows, of which the operand has rows for some.
#[test]
fn an_optional_without_rows_in_a_subquery_and_for_some_rows() {
    check_on(
        GRAPH,
        &[
            (
                "MATCH (n:A) RETURN VALUE { OPTIONAL MATCH (n) (m) WHERE FALSE \
                 RETURN CARDINALITY([n.k]) + COALESCE(m.k, 10) } AS v",
                "11",
            ),
            (
                "MATCH (n:A) RETURN VALUE { OPTIONAL { MATCH (:B) WHERE FALSE MATCH (n) (m) } \
                 RETURN n.k + COALESCE(m.k, 10) } AS v",
                "11",
            ),
            (
                "MATCH (n) OPTIONAL MATCH (n) (m:B) RETURN n.k AS n, m.k AS m",
                "1, NULL; 2, 2",
            ),
            (
                "MATCH (n) OPTIONAL { MATCH (n) (m) MATCH (m)-[:R]->(b) } \
                 RETURN n.k AS n, m.k AS m, b.k AS b",
                "1, 1, 2; 2, NULL, NULL",
            ),
            (
                "MATCH (n:A) OPTIONAL MATCH (n) (m) (o) WHERE FALSE \
                 RETURN n.k AS n, m.k AS m, o.k AS o",
                "1, NULL, NULL",
            ),
            (
                "MATCH (n:A), (b:B) OPTIONAL MATCH (n) (m), (b) (o) WHERE FALSE \
                 RETURN n.k AS n, m.k AS m, b.k AS b, o.k AS o",
                "1, NULL, 2, NULL",
            ),
            (
                "MATCH (n:A) OPTIONAL MATCH ANY SHORTEST (n)-[:R]->*(b:A) (o), (n) (m) \
                 WHERE FALSE RETURN n.k AS n, m.k AS m, b.k AS b, o.k AS o",
                "1, NULL, NULL, NULL",
            ),
            (
                "MATCH (n:A) RETURN n.k AS n, 0 AS m UNION ALL \
                 MATCH (n:A) OPTIONAL { MATCH (n) (m) MATCH (:B) WHERE FALSE } \
                 RETURN n.k AS n, m.k AS m",
                "1, 0; 1, NULL",
            ),
        ],
    );
}

/// The two statements that the reference evaluator found, and each part of
/// them changed alone: the clause, the condition, and an edge in place of the
/// node patterns that follow each other.
#[test]
fn a_condition_that_is_never_true_gives_no_match() {
    let mut cases: Vec<(String, &str)> = vec![
        (
            "MATCH (n2:A) OPTIONAL { MATCH () WHERE NULL OPTIONAL MATCH (n2) (n16) } \
             RETURN DISTINCT n2.k AS c19"
                .into(),
            "1",
        ),
        (
            "MATCH (n1:A) OPTIONAL MATCH (n1) ((n3) ( WHERE NULL)) RETURN n3.k AS c7".into(),
            "NULL",
        ),
    ];
    for cond in ["NULL", "FALSE", "n.missing = 1", "n.k = 9"] {
        for pattern in [
            "(n) ((m) ( WHERE COND))",
            "(n) (m) ( WHERE COND)",
            "(n) (m WHERE COND)",
            "(n WHERE COND) (m)",
            "(n) (m) WHERE COND",
            "(n)-[:R]->(m WHERE COND)",
            "(n)-[:R]->(m) WHERE COND",
            "(n)-[:R]->(m) ( WHERE COND)",
        ] {
            let pattern = pattern.replace("COND", cond);
            for (clause, want) in [
                ("MATCH PATTERN", ""),
                ("OPTIONAL MATCH PATTERN", "1, NULL"),
                ("OPTIONAL { MATCH PATTERN }", "1, NULL"),
                ("OPTIONAL { MATCH (:B) MATCH PATTERN }", "1, NULL"),
                ("OPTIONAL { MATCH PATTERN MATCH (:B) }", "1, NULL"),
                ("OPTIONAL { MATCH (:B) OPTIONAL MATCH PATTERN }", "1, NULL"),
            ] {
                let clause = clause.replace("PATTERN", &pattern);
                cases.push((
                    format!("MATCH (n:A) {clause} RETURN n.k AS n, m.k AS m"),
                    want,
                ));
            }
        }
    }
    let cases: Vec<(&str, &str)> = cases.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check_on(GRAPH, &cases);
}
