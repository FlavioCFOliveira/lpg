//! Path patterns that the path matcher runs, beside others and beside the
//! clauses around them (rmp #570 to #574): what is evaluated before and after
//! a variable is bound, names shared between path patterns, and how often a
//! match is returned. The answers are worked out by hand from the rules in
//! TS-20, on one small graph.

use super::tests::support::rows_in;
use crate::query::exec::Params;
use crate::storage::engine::Engine;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::lexical::lexical;

/// Three nodes and an edge of every kind: `w` numbers the edges.
const GRAPH: &str = "INSERT (a:A {k: 1})-[:X {w: 1}]->(b:B {k: 2})-[:X {w: 2}]->(c:C {k: 3}), \
     (a)-[:Y {w: 3}]->(c), (b)~[:U {w: 4}]~(c), (a)-[:X {w: 5}]->(a), (c)~[:U {w: 6}]~(c)";

/// A path pattern of the path matcher with one match: `x` is node 1, `e` edge
/// 3 and `y` node 3.
const ONE: &str = "((x)-[e:Y]->(y) | (x)-[e:Y]->(y))";

/// The rows of the last of `texts`, separated by ` ;; `, sorted, or `!` and
/// the GQLSTATUS of the failure. What they write is not kept.
fn outcome(e: &Engine, texts: &str) -> String {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut last = String::new();
    for text in texts.split(" ;; ") {
        match rows_in(&mut tx, text, &Params::new()) {
            Ok(rows) => {
                let row = |r: &Vec<_>| r.iter().map(lexical).collect::<Vec<_>>().join(", ");
                let mut rows: Vec<String> = rows.iter().map(row).collect();
                rows.sort();
                last = rows.join("; ");
            }
            Err(e) => return format!("!{}", e.code()),
        }
    }
    last
}

/// Fails with every case whose outcome is not the expected one. `ONE` stands
/// for [`ONE`].
fn check(cases: &[(&str, &str)]) {
    check_on(GRAPH, cases);
}

/// [`check`] on what the statement `graph` inserts.
pub(super) fn check_on(graph: &str, cases: &[(&str, &str)]) {
    let (_d, e) = db();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    rows_in(&mut tx, graph, &Params::new()).unwrap();
    tx.commit().unwrap();
    let mut wrong = Vec::new();
    for (text, want) in cases {
        let text = text.replace("ONE", ONE);
        let got = outcome(&e, &text);
        if got != *want {
            wrong.push(format!("{text}\n  got  {got}\n  want {want}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {}:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

/// [`check`] with the two path patterns of each case in both orders.
fn check_both(cases: &[(&str, &str, &str, &str, &str)]) {
    let texts: Vec<(String, &str)> = cases
        .iter()
        .flat_map(|(before, p, q, after, want)| {
            [(p, q), (q, p)].map(|(p, q)| (format!("{before} {p}, {q} {after}"), *want))
        })
        .collect();
    let cases: Vec<(&str, &str)> = texts.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check(&cases);
}

/// A condition of one path pattern reads what another one binds.
#[test]
fn a_condition_waits_for_the_other_path_pattern() {
    const M: &str = "MATCH";
    check_both(&[
        (M, "ONE", "(z {k: y.k})", "RETURN z.k, x.k", "3, 1"),
        (M, "ONE", "(p)-[f WHERE f.w > e.w]->(q)", "RETURN f.w", "5"),
        (
            M,
            "ONE",
            "(p)-[f WHERE f.w < e.w]->(q)",
            "RETURN f.w",
            "1; 2",
        ),
        (M, "ONE", "(n WHERE SAME(n, y))", "RETURN n.k", "3"),
        (
            M,
            "ONE",
            "(n WHERE EXISTS {(n)-[]->(y)})",
            "RETURN n.k",
            "1; 2",
        ),
        (
            M,
            "ONE",
            "(n)",
            "WHERE EXISTS {(n)-[]->(y)} RETURN n.k",
            "1; 2",
        ),
        (
            M,
            "ONE",
            "(n {k: VALUE {MATCH (m) WHERE SAME(m, y) RETURN m.k}})",
            "RETURN n.k",
            "3",
        ),
        (
            M,
            "p = ONE",
            "(n WHERE n.k = PATH_LENGTH(p))",
            "RETURN n.k",
            "1",
        ),
        (
            M,
            "(a {k: 1}) (-[g:X]->{2} | -[g:X]->{2}) (c {k: 3})",
            "(n WHERE n.k = SIZE(g))",
            "RETURN n.k",
            "2",
        ),
        (
            M,
            "ONE",
            "(s {k: 1}) ((u)-[h]->(v) WHERE h.w < e.w){1,2} (t)",
            "RETURN t.k",
            "2; 3",
        ),
        (
            "MATCH REPEATABLE ELEMENTS",
            "ONE",
            "ANY SHORTEST (s {k: 1})-[h]->{1,3}(t WHERE t.k = y.k)",
            "RETURN SIZE(h)",
            "1",
        ),
        (
            M,
            "ONE",
            "((n WHERE n.k = y.k) | (n WHERE n.k = y.k))",
            "RETURN n.k",
            "3",
        ),
        (
            "MATCH REPEATABLE ELEMENTS",
            "ANY SHORTEST (s)-[h]->{1,2}(t WHERE t.k = u.k + 1)",
            "((u)-[g:X {w: 1}]->(v) | (u)-[g:X {w: 1}]->(v))",
            "RETURN s.k, SIZE(h)",
            "1, 1",
        ),
        (
            M,
            "(a {k: 1}) (-[f:Y]->(b))? (c)",
            "(d {k: b.k})",
            "RETURN d.k",
            "3",
        ),
        (
            M,
            "ONE",
            "((u)-[g:X]->(v) | (u)-[g:X]->(v))",
            "WHERE v.k = y.k RETURN g.w",
            "2",
        ),
        (
            M,
            "ONE",
            "((u)-[g:X]->(v) | (u)-[g:X]->(v))",
            "WHERE e.w > g.w OR u.k = 2 RETURN g.w",
            "1; 2",
        ),
        (M, "ONE", "(y:C)", "RETURN x.k", "1"),
        (M, "ONE", "(y:B)", "RETURN x.k", ""),
    ]);
    check(&[
        // Inside one path pattern, along and against its direction.
        (
            "MATCH (a) (-[e]->(x WHERE x.k < c.k) | <-[e]-(x WHERE x.k < c.k)) -[f]->(c) \
             RETURN a.k, x.k, c.k",
            "1, 1, 2; 1, 1, 3; 1, 2, 3; 2, 1, 3; 3, 1, 2",
        ),
        (
            "MATCH (c) MATCH (a) (-[e]->(x WHERE x.k < c.k) | <-[e]-(x WHERE x.k < c.k)) \
             -[f]->(c) RETURN a.k, x.k, c.k",
            "1, 1, 2; 1, 1, 3; 1, 2, 3; 2, 1, 3; 3, 1, 2",
        ),
        (
            "MATCH (a {k: 1}) ((x)-[e:X]->(y) WHERE e.w < b.k){1,2} (b) RETURN b.k",
            "2; 3",
        ),
        (
            "MATCH (a {k: 1}) (((x)-[e:X]->(y) WHERE e.w < b.k){1}){1,2} (b) RETURN b.k",
            "2; 3",
        ),
    ]);
}

/// A node, an edge or a path of one path pattern in another one.
#[test]
fn a_name_joins_two_path_patterns() {
    const M: &str = "MATCH";
    const R: &str = "MATCH REPEATABLE ELEMENTS";
    const SAME: &str = "((u)-[g:X {w: 1}]->(v) | (u)-[g:X {w: 1}]->(v))";
    check_both(&[
        (
            M,
            "ONE",
            "(y)-[f]-(z)",
            "RETURN f.w, z.k",
            "2, 2; 4, 2; 6, 3",
        ),
        (
            R,
            "ONE",
            "(y)-[f]-(z)",
            "RETURN f.w, z.k",
            "2, 2; 3, 1; 4, 2; 6, 3",
        ),
        // An edge variable.
        (M, "ONE", "(x)-[e]->(z)", "RETURN z.k", "!42000"),
        (R, "ONE", "(x)-[e]->(z)", "RETURN z.k", "3"),
        (
            R,
            "(x)-[e]->(z)",
            "((z)<-[e]-(x) | (z)<-[e]-(x))",
            "RETURN e.w",
            "1; 2; 3; 5",
        ),
        (
            R,
            "()-[e:X]->()",
            "((a)-[e:Y]->(b) | (a)-[e:X]->(b))",
            "RETURN e.w",
            "1; 2; 5",
        ),
        // Those that no other path pattern may name.
        (M, "(a) (-[e]->(b))? (c)", "(b)", "RETURN c.k", "!42000"),
        (M, "(a)-[e]->{1,2}(b)", "()-[e]->()", "RETURN b.k", "!42000"),
        (M, "p = (a)", "(p)", "RETURN a.k", "!42000"),
        (M, "(q = (a)-[]->(b))", "(q)", "RETURN a.k", "!42000"),
        // An end node of a selection, and of two.
        (
            M,
            "ANY SHORTEST (a)-[e]->{1,3}(b)",
            "(b:C)",
            "RETURN a.k, SIZE(e)",
            "1, 1; 2, 1",
        ),
        (
            R,
            "ALL SHORTEST (a {k: 1})-[e]->{1,3}(b)",
            "ALL SHORTEST (c {k: 2})-[f]->{0,2}(b)",
            "RETURN b.k, SIZE(e), SIZE(f)",
            "2, 1, 0; 3, 1, 1",
        ),
        // Edges that must differ, an undirected self-loop among them.
        (
            M,
            "((a {k: 3})~[e]~(b) | (a {k: 3})~[e]~(b))",
            "(c)~[f]~(d)",
            "RETURN e.w, f.w",
            "4, 6; 6, 4; 6, 4",
        ),
        (
            M,
            "((a {k: 3})~[e]~(b) | (a {k: 3})~[e]~(b))",
            "((c)~[f]~(d) | (c)~[f]~(d))",
            "RETURN e.w, f.w",
            "4, 6; 6, 4; 6, 4",
        ),
        (
            R,
            "((a {k: 3})~[e]~(b) | (a {k: 3})~[e]~(b))",
            "(c)~[f]~(d)",
            "RETURN e.w, f.w",
            "4, 4; 4, 4; 4, 6; 6, 4; 6, 4; 6, 6",
        ),
        // Operands that bind the end nodes the other way round.
        (
            M,
            "((a {k: 1})-[:Y]->(b) | (b)-[:Y]->(a {k: 3}))",
            "(a)",
            "RETURN a.k, b.k",
            "1, 3; 3, 1",
        ),
        // Two names of one node.
        (M, "ONE", "(y)(z)", "RETURN z.k", "3"),
        (M, "ONE", "(z)(y)", "RETURN z.k", "3"),
        // Two matches: the pairs of name and node are in another order.
        (M, "((x)(y) | (y)(x))", "(x:A)", "RETURN y.k", "1; 1"),
    ]);
    let three = |last: &str| {
        [
            format!("MATCH {ONE}, {SAME}, {last} RETURN x.k, u.k"),
            format!("MATCH {last}, {SAME}, {ONE} RETURN x.k, u.k"),
            format!("MATCH {SAME}, {last}, {ONE} RETURN x.k, u.k"),
        ]
    };
    let texts: Vec<(String, &str)> = [("(x)(u)", "1, 1"), ("(u)(x)", "1, 1"), ("(x)(v)", "")]
        .into_iter()
        .flat_map(|(last, want)| three(last).map(|t| (t, want)))
        .collect();
    let cases: Vec<(&str, &str)> = texts.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check(&cases);
}

/// A variable of an earlier clause, also one that holds NULL.
#[test]
fn a_path_pattern_joins_an_earlier_clause() {
    check(&[
        (
            "OPTIONAL MATCH (n:Z) MATCH ((n)-[]->(m) | (n)<-[]-(m)) RETURN m.k",
            "",
        ),
        ("OPTIONAL MATCH (n:Z) MATCH (n)-[]->{0,1}(m) RETURN m.k", ""),
        (
            "OPTIONAL MATCH (n:Z) MATCH (a) (()-[]->(n) | ()<-[]-(n)) () RETURN a.k",
            "",
        ),
        (
            "OPTIONAL MATCH (n:Z) MATCH (a) (-[]->(n)-[]-> | <-[]-(n)<-[]-) (b) RETURN a.k",
            "",
        ),
        (
            "OPTIONAL MATCH ()-[e:Q]->() MATCH ((a)-[e]->(b) | (a)<-[e]-(b)) RETURN a.k",
            "",
        ),
        (
            "OPTIONAL MATCH ()-[e:Q]->() MATCH (a)-[e]->(b) RETURN a.k",
            "",
        ),
        (
            "MATCH ()-[e:Y]->() MATCH ((a)-[e]->(b) | (b)<-[e]-(a)) RETURN a.k, b.k",
            "1, 3; 1, 3",
        ),
        (
            "MATCH ONE RETURN y NEXT MATCH ((y)~[f]~(z) | (y)~[f]~(z)) RETURN z.k",
            "2; 3",
        ),
        (
            "MATCH (a {k: 1}) (-[e:Y]->(b))? (c) MATCH (b)-[]-(d) RETURN d.k",
            "1; 2; 2; 3",
        ),
        (
            "MATCH (a {k: 3}) MATCH ((a)-[:Y]->(b) | (b)-[:Y]->(a)) RETURN a.k, b.k",
            "3, 1",
        ),
        // A variable that holds an element as a value (rmp #605).
        (
            "MATCH (n) RETURN COLLECT_LIST(n) AS l NEXT FOR v IN l \
             MATCH ((v)-[e:Y]->(w) | (v)-[e:Y]->(w)) RETURN v.k, w.k",
            "1, 3",
        ),
        (
            "MATCH (n) LET v = n MATCH ANY SHORTEST (v)-[e]->{1,2}(w:C) RETURN v.k, SIZE(e)",
            "1, 1; 2, 1",
        ),
        (
            "MATCH (n) LET v = n OPTIONAL MATCH ((v)-[e:Y]->(w) | (v)-[e:Y]->(w)) \
             RETURN v.k, w.k",
            "1, 3; 2, NULL; 3, NULL",
        ),
        (
            "MATCH (n) LET v = n FILTER EXISTS {((v)-[:Y]->() | (v)-[:Y]->())} RETURN v.k",
            "1",
        ),
        (
            "MATCH ()-[f:X]->() LET e = f MATCH ((a)-[e]->(b) | (a)-[e]->(b)) RETURN e.w, b.k",
            "1, 2; 2, 3; 5, 1",
        ),
        (
            "MATCH (n) LET v = n MATCH (z {k: y.k}), ((v)-[e:Y]->(y) | (v)-[e:Y]->(y)) \
             RETURN v.k, z.k",
            "1, 3",
        ),
        // Only the edges of one graph pattern differ.
        (
            "MATCH ()-[e:Y]->() MATCH ((a)-[f:Y]->(b) | (a)-[f:Y]->(b)) RETURN COUNT(*)",
            "1",
        ),
    ]);
}

/// `OPTIONAL MATCH` keeps a row for which the whole graph pattern has no match.
#[test]
fn an_optional_match_of_the_path_matcher() {
    check(&[
        (
            "MATCH (n) OPTIONAL MATCH ((n)-[e:Y]->(m) | (n)-[e:Y]->(m)) RETURN n.k, m.k",
            "1, 3; 2, NULL; 3, NULL",
        ),
        (
            "MATCH (n) OPTIONAL MATCH (z WHERE z.k > y.k), ((n)-[e:X]->(y) | (n)-[e:X]->(y)) \
             RETURN n.k, y.k, z.k",
            "1, 1, 2; 1, 1, 3; 1, 2, 3; 2, NULL, NULL; 3, NULL, NULL",
        ),
        (
            "MATCH (n) OPTIONAL MATCH ((n)-[e:X]->(y) | (n)-[e:X]->(y)), (z WHERE z.k > y.k) \
             RETURN n.k, y.k, z.k",
            "1, 1, 2; 1, 1, 3; 1, 2, 3; 2, NULL, NULL; 3, NULL, NULL",
        ),
        (
            "MATCH (n) OPTIONAL MATCH ANY SHORTEST (n)-[g]->{1,2}(m:C) WHERE SIZE(g) = 2 \
             RETURN n.k, m.k",
            "1, NULL; 2, NULL; 3, NULL",
        ),
        (
            "MATCH (a {k: 1}) (-[e:Y]->(b))? (c) RETURN COUNT(b), COUNT(*)",
            "1, 2",
        ),
    ]);
}

/// The path matcher in a subquery, and a subquery in the path matcher.
#[test]
fn subqueries_and_the_path_matcher() {
    check(&[
        (
            "MATCH (n) WHERE EXISTS {MATCH ((n)-[e:Y]->() | (n)~[e:U]~(n))} RETURN n.k",
            "1; 3",
        ),
        (
            "MATCH (n) RETURN n.k, VALUE {MATCH ((n)-[e]->(m) |+| (n)-[e]->(m)) \
             RETURN COUNT(*)} AS c",
            "1, 6; 2, 2; 3, 0",
        ),
        (
            "MATCH (a {k: 1}) ((x)-[f]->(y) WHERE EXISTS {(y)~[]~()}){1,2} (b) RETURN b.k",
            "2; 3; 3",
        ),
        (
            "MATCH (a {k: 1}) (((x)-[f]->(y) WHERE EXISTS {(y)~[]~()}) \
             | ((x)-[f]->(y) WHERE EXISTS {(y)~[]~()})){1,2} (b) RETURN b.k",
            "2; 3; 3",
        ),
        (
            "MATCH (a {k: 1}) (-[e:Y]->(b))? (c) WHERE EXISTS {(b)-[]-()} RETURN c.k",
            "3",
        ),
        (
            "MATCH (a {k: 1}) (-[e:Y]->(b))? (c) WHERE NOT EXISTS {(b)-[]-()} RETURN c.k",
            "1",
        ),
        (
            "MATCH ONE WHERE EXISTS {MATCH ((x)-[:X]->(q) | (x)-[:X]->(q)), (q)-[:X]->(y)} \
             RETURN x.k, y.k",
            "1, 3",
        ),
        (
            "MATCH ONE WHERE EXISTS {MATCH (q)-[:X]->(y), ((x)-[:Y]->(q) | (x)-[:Y]->(q))} \
             RETURN x.k, y.k",
            "",
        ),
    ]);
}

/// What a clause writes for each match, once.
#[test]
fn writes_after_the_path_matcher() {
    check(&[
        (
            "MATCH ONE INSERT (y)-[:N]->(x) ;; MATCH (p)-[:N]->(q) RETURN p.k, q.k",
            "3, 1",
        ),
        (
            "MATCH (z {k: y.k}), ONE INSERT (z)-[:N]->(x) ;; MATCH (p)-[:N]->(q) RETURN p.k, q.k",
            "3, 1",
        ),
        (
            "MATCH (a {k: 1}) (-[e:Y]->(b))? (c) SET c.z = c.k * 10 ;; \
             MATCH (n) RETURN n.k, n.z",
            "1, 10; 2, NULL; 3, 30",
        ),
        (
            "MATCH (a {k: 1}) (-[e:Y]->(b))? (c) SET b.z = 1 ;; \
             MATCH (n) WHERE n.z = 1 RETURN n.k",
            "3",
        ),
        (
            "MATCH ((a)-[e:X]->(b) | (a)-[e:Y]->(b)) DELETE e ;; MATCH ()-[e]-() \
             RETURN COUNT(DISTINCT e)",
            "2",
        ),
        (
            "MATCH (a {k: 1}) (-[e:Y]->(b))? (c) DELETE e ;; MATCH ()-[e]->() RETURN e.w",
            "1; 2; 5",
        ),
        (
            "MATCH ((a)-[:Y]->() |+| (a)-[:Y]->()) INSERT (:N) ;; MATCH (n:N) RETURN COUNT(*)",
            "2",
        ),
        (
            "MATCH ((a)-[:Y]->() | (a)-[:Y]->()) INSERT (:N) ;; MATCH (n:N) RETURN COUNT(*)",
            "1",
        ),
    ]);
}

/// How often a match is returned.
#[test]
fn a_match_is_returned_once_per_way_that_counts() {
    check(&[
        (
            "MATCH (a {k: 2})-[e:X]->{0,2}(b) | (a {k: 2})-[e:X]->{0,1}(b) RETURN b.k",
            "2; 3",
        ),
        (
            "MATCH (a {k: 2})-[e:X]->{0,2}(b) |+| (a {k: 2})-[e:X]->{0,1}(b) RETURN b.k",
            "2; 2; 3; 3",
        ),
        ("MATCH (a {k: 1}) (-[:Y]->)? (b) RETURN b.k", "1; 3"),
        ("MATCH (a {k: 1}) -[:Y]->{0,1} (b) RETURN b.k", "1; 3"),
        // Undirected edges and self-loops.
        ("MATCH (a {k: 3}) (~[e]~(b) | ~[e]~(b)) RETURN b.k", "2; 3"),
        (
            "MATCH (a {k: 3}) (~[e]~(b) |+| ~[e]~(b)) RETURN b.k",
            "2; 2; 3; 3",
        ),
        (
            "MATCH (a {k: 1}) (-[e]-(b) | <-[e]-(b)) RETURN b.k",
            "1; 2; 3",
        ),
        ("MATCH (a) (-[e]-> | <-[e]-) (a) RETURN a.k", "1"),
        ("MATCH (a) (~[e]~ | -[e]->) (a) RETURN a.k", "1; 3"),
        (
            "MATCH REPEATABLE ELEMENTS (a {k: 2}) (~[]~ | ~[]~){2} (b) RETURN b.k",
            "2; 3",
        ),
        (
            "MATCH REPEATABLE ELEMENTS (a {k: 2}) ~[]~{2} (b) RETURN b.k",
            "2; 3",
        ),
        (
            "MATCH REPEATABLE ELEMENTS TRAIL (a {k: 3}) (~[]~ | ~[]~){2} (b) RETURN b.k",
            "2",
        ),
        (
            "MATCH REPEATABLE ELEMENTS ACYCLIC (a {k: 3}) (~[]~ | ~[]~){2} (b) RETURN b.k",
            "",
        ),
        (
            "MATCH REPEATABLE ELEMENTS SIMPLE (a {k: 3}) (~[]~ | ~[]~){2} (b) RETURN b.k",
            "3",
        ),
        (
            "MATCH REPEATABLE ELEMENTS SIMPLE (a {k: 3})~[]~()~[]~(b) RETURN b.k",
            "3",
        ),
        (
            "MATCH REPEATABLE ELEMENTS p = (a {k: 1}) (TRAIL -[:X]->{1,3}) \
             (TRAIL -[:X]->{1,3}) (b {k: 1}) RETURN PATH_LENGTH(p)",
            "2",
        ),
    ]);
}

/// Two matches are one when they bind the same variables at the same places
/// of the path, in the same order ("Graph Pattern Matching in GQL and
/// SQL/PGQ", SIGMOD 2022, section 6.5; rmp #572). `LOOP` is edge 5, from node
/// 1 to itself, so a variable at its start and one at its end have one value.
#[test]
fn matches_differ_by_the_places_of_their_variables() {
    let cases = [
        // First or last.
        ("MATCH (x)LOOP() | ()LOOP(x) RETURN x.k", "1; 1"),
        ("MATCH (x)LOOP() | (x)LOOP() RETURN x.k", "1"),
        ("MATCH (x)LOOP(x) | (x)LOOP() RETURN x.k", "1; 1"),
        (
            "MATCH (x)LOOP(x) | (x)LOOP() | ()LOOP(x) RETURN x.k",
            "1; 1; 1",
        ),
        (
            "MATCH (x)~[:U {w: 6}]~() | ()~[:U {w: 6}]~(x) RETURN x.k",
            "3; 3",
        ),
        ("MATCH (x)-[:Y]->() | ()-[:Y]->(x) RETURN x.k", "1; 3"),
        // The names of one node, in either order.
        (
            "MATCH (x)(y)LOOP() | (y)(x)LOOP() RETURN x.k, y.k",
            "1, 1; 1, 1",
        ),
        ("MATCH (x)(y)LOOP() | (x)(y)LOOP() RETURN x.k, y.k", "1, 1"),
        // With an edge variable.
        (
            "MATCH (x)-[e:X {w: 5}]->() | ()-[e:X {w: 5}]->(x) RETURN x.k, e.w",
            "1, 5; 1, 5",
        ),
        (
            "MATCH (x)-[e:X {w: 5}]->() | (x)-[e:X {w: 5}]->() RETURN x.k, e.w",
            "1, 5",
        ),
        (
            "MATCH REPEATABLE ELEMENTS \
             (-[e:X {w: 5}]->()LOOP | LOOP()-[e:X {w: 5}]->) RETURN e.w",
            "5; 5",
        ),
        // Operands that bind different variables.
        (
            "MATCH (x)LOOP() | ()LOOP(y) | (y)LOOP() RETURN x.k, y.k",
            "1, NULL; NULL, 1; NULL, 1",
        ),
        (
            "MATCH (x)-[:Y]->(y) | (x)-[:Y]->() | (x)-[:Y]->(y) RETURN x.k, y.k",
            "1, 3; 1, NULL",
        ),
        // Inside a quantifier.
        ("MATCH ((x)LOOP() | ()LOOP(x)){1} RETURN SIZE(x)", "1; 1"),
        (
            "MATCH REPEATABLE ELEMENTS ((x)LOOP() | ()LOOP(x)){2} RETURN SIZE(x)",
            "2; 2; 2; 2",
        ),
        // The iterations of two quantifiers bind one name.
        (
            "MATCH ((x)-[:Y]->()){1} | ((x)-[:Y]->()){1,2} RETURN SIZE(x)",
            "1",
        ),
        (
            "MATCH ((x)LOOP()){1} | (()LOOP(x)){1} RETURN SIZE(x)",
            "1; 1",
        ),
        // A subpath.
        (
            "MATCH REPEATABLE ELEMENTS ((p = LOOP)LOOP | LOOP(p = LOOP)) RETURN PATH_LENGTH(p)",
            "1; 1",
        ),
        // The matches are merged before the selection.
        ("MATCH ANY SHORTEST ((x)LOOP() | ()LOOP(x)) RETURN x.k", "1"),
        (
            "MATCH ALL SHORTEST ((x)LOOP() | ()LOOP(x)) RETURN x.k",
            "1; 1",
        ),
        (
            "MATCH SHORTEST 3 PATHS ((x)LOOP() | ()LOOP(x) | (x)LOOP()) RETURN x.k",
            "1; 1",
        ),
        (
            "MATCH REPEATABLE ELEMENTS \
             ANY SHORTEST (a {k: 1}) (((x)LOOP() | ()LOOP(x)) -[:Y]->()){1,} (b {k: 3}) \
             FOR v IN x RETURN v.k",
            "1",
        ),
        (
            "MATCH REPEATABLE ELEMENTS \
             ALL SHORTEST (a {k: 1}) (((x)LOOP() | ()LOOP(x)) -[:Y]->()){1,} (b {k: 3}) \
             FOR v IN x RETURN v.k",
            "1; 1",
        ),
        // From the last node, which is bound.
        (
            "MATCH (b {k: 1}) MATCH ((x)LOOP() | ()LOOP(x)) (b) RETURN x.k",
            "1; 1",
        ),
    ];
    let texts = cases.map(|(t, want)| (t.replace("LOOP", "-[:X {w: 5}]->"), want));
    check(&texts.each_ref().map(|(t, want)| (t.as_str(), *want)));
}

/// A selection, over the matches and not over the paths.
#[test]
fn a_selection_counts_matches_or_lengths() {
    const R: &str = "MATCH REPEATABLE ELEMENTS";
    let walks = [
        // Walks from node 1 to node 2: the self-loop any number of times, then
        // edge 1.
        (
            "SHORTEST 3 PATHS (a {k: 1}) -[e:X]->{1,} (b {k: 2}) RETURN SIZE(e)",
            "1; 2; 3",
        ),
        (
            "SHORTEST 3 PATHS (a {k: 1}) (-[e:X]-> | -[e:X]->){1,} (b {k: 2}) RETURN SIZE(e)",
            "1; 2; 3",
        ),
        (
            "SHORTEST 3 PATHS (a {k: 1}) (-[e:X]-> |+| -[e:X]->){1,} (b {k: 2}) RETURN SIZE(e)",
            "1; 1; 2",
        ),
        (
            "SHORTEST 2 GROUPS (a {k: 1}) (-[e:X]-> |+| -[e:X]->){1,} (b {k: 2}) RETURN SIZE(e)",
            "1; 1; 2; 2; 2; 2",
        ),
        (
            "p = SHORTEST 3 PATHS (a {k: 1}) (-[:X]->{1,}){1,} (b {k: 2}) RETURN PATH_LENGTH(p)",
            "1; 2; 3",
        ),
        (
            "p = SHORTEST 3 PATHS (a {k: 1}) (-[e:X]->{1,}){1,} (b {k: 2}) RETURN PATH_LENGTH(p)",
            "1; 2; 2",
        ),
        // Two matches of one path that differ by the variable of an iteration
        // which is not over.
        (
            "ALL SHORTEST (a {k: 1}) (((x)-[:X]->() | ()-[:X]->(x)) -[:X]->()){1,} (b {k: 3}) \
             FOR v IN x RETURN v.k",
            "1; 2",
        ),
        (
            "ALL SHORTEST (a {k: 1}) ((()-[f:X]->() | ()-[:X]->()) -[:X]->()){1,} (b {k: 3}) \
             RETURN SIZE(f)",
            "0; 1",
        ),
        (
            "SHORTEST 2 PATHS (a {k: 1}) (((x)-[:X]->() | ()-[:X]->(x)) -[:X]->()){1} (b {k: 3}) \
             FOR v IN x RETURN v.k",
            "1; 2",
        ),
    ];
    let texts: Vec<(String, &str)> = walks.map(|(t, w)| (format!("{R} {t}"), w)).into();
    let cases: Vec<(&str, &str)> = texts.iter().map(|(t, w)| (t.as_str(), *w)).collect();
    check(&cases);
    check(&[
        (
            "MATCH (a {k: 1})-[e]->{1,2}(b) KEEP ALL SHORTEST RETURN b.k, SIZE(e)",
            "1, 1; 2, 1; 3, 1",
        ),
        (
            "MATCH ALL SHORTEST ((a {k: 1})-[:Y]->(b) |+| (a {k: 1})-[:Y]->(b)) RETURN b.k",
            "3; 3",
        ),
        (
            "MATCH ANY ((a {k: 1})-[:Y]->(b) |+| (a {k: 1})-[:Y]->(b)) RETURN b.k",
            "3",
        ),
        (
            "MATCH SHORTEST 2 GROUPS (a {k: 1})-[e]->{1,3}(b {k: 3}) RETURN SIZE(e)",
            "1; 2; 2",
        ),
        (
            "MATCH SHORTEST 2 GROUPS (a {k: 1}) (-[e]->{1,3} | -[e]->{1,2}) (b {k: 3}) \
             RETURN SIZE(e)",
            "1; 2; 2",
        ),
        (
            "MATCH (a {k: 1}) (-[e]->{1,3} | -[e]->{1,2}) (b {k: 3}) KEEP SHORTEST 2 GROUPS \
             RETURN SIZE(e)",
            "1; 2; 2",
        ),
        (
            "MATCH (a {k: 1})-[e]->{1,3}(b {k: 3}), (c {k: 2})-[f]->{1,2}(d {k: 3}) \
             KEEP SHORTEST 1 GROUP RETURN SIZE(e), SIZE(f)",
            "1, 1",
        ),
        // The condition after the selection does not make it choose again.
        (
            "MATCH (a {k: 1})-[e]->{1,3}(b {k: 3}) KEEP ANY SHORTEST WHERE SIZE(e) = 2 RETURN b.k",
            "",
        ),
        (
            "MATCH (a {k: 1}) (-[e]->{1,3} | -[e]->{1,3}) (b {k: 3}) KEEP ANY SHORTEST \
             WHERE SIZE(e) = 2 RETURN b.k",
            "",
        ),
        (
            "MATCH ANY SHORTEST (a) (-[e]- | -[e]-){1,3} (a) RETURN a.k, SIZE(e)",
            "1, 1; 2, 2; 3, 1",
        ),
    ]);
}

#[test]
fn path_patterns_that_read_each_other_have_an_order() {
    check(&[
        // Each names a node of the other one.
        (
            "MATCH REPEATABLE ELEMENTS ALL SHORTEST (x:A)-[]->{0,1}(p), \
             ALL SHORTEST (y:A)-[]->{0,1}(q), ALL SHORTEST (x)(y)-[]->{0,1}(r), \
             ALL SHORTEST (y)(x)-[]->{0,1}(s) RETURN COUNT(*)",
            "81",
        ),
        // The second, the first, the third: `c` is node 3, and `d` and `h`
        // are node 2 or 3.
        (
            "MATCH REPEATABLE ELEMENTS ANY (a)-[:Y]->(b WHERE b.k = c.k), ANY (c)~[]~{1}(d), \
             ANY (c WHERE c.k > a.k)~[]~{1}(h) RETURN COUNT(*)",
            "4",
        ),
        // The conditions read a variable of an earlier clause.
        (
            "MATCH (c:C) MATCH ANY (a)-[:Y]->(b WHERE b.k = c.k), \
             ANY (d)-[:X]->(f WHERE f.k = c.k AND f.k = b.k) RETURN d.k",
            "2",
        ),
        // No order exists.
        (
            "MATCH ANY (a)-[:Y]->(b WHERE b.k = c.k), ANY (c WHERE c.k > a.k)~[]~{1}(d) \
             RETURN COUNT(*)",
            "!42000",
        ),
    ]);
}

/// Rmp #614: a name between the ends of a selection may be shared when the
/// path pattern itself makes it an end node in every match, whatever the other
/// path patterns say of it. The statements are those that generated runs
/// found, in both orders of the two names.
#[test]
fn an_end_node_of_a_selection_is_one_by_its_own_pattern() {
    // Nodes 1 and 2 in a directed and in an undirected cycle; node 3 has a
    // loop.
    const CYCLES: &str = "INSERT (a {k: 1})-[:S]->(b {k: 2})-[:S]->(a), (a)-[:S]->(c {k: 3}), \
         (a)~[:U]~(b), (a)~[:U]~(b), (c)-[:T]->(c)";
    check_on(
        CYCLES,
        &[
            // The edge to node 3, then the directed cycle from node 1.
            (
                "MATCH ANY <-/S/- (n5) ((n12) -[]->{2,}) (n5), (n12) RETURN n5.k, n12.k",
                "1, 1",
            ),
            (
                "MATCH ANY <-/S/- (n12) ((n5) -[]->{2,}) (n5), (n12) RETURN n5.k, n12.k",
                "1, 1",
            ),
            // A simple path does not come back to a node inside it.
            (
                "MATCH ANY SIMPLE <-/S/- (n5) ((n12) -[]->{2,}) (n5), (n12) RETURN n5.k",
                "",
            ),
            // The undirected cycle in both directions, after each of the two
            // edges from node 1 and the one from node 2.
            (
                "MATCH (n1) MATCH ALL SHORTEST <-[]- (n7) (n1) ~{2,} (n7) RETURN n1.k",
                "1; 1; 1; 1; 2; 2",
            ),
            (
                "MATCH (n1) MATCH ALL SHORTEST <-[]- (n1) (n7) ~{2,} (n7) RETURN n1.k",
                "1; 1; 1; 1; 2; 2",
            ),
            (
                "MATCH (n1) MATCH ALL SHORTEST SIMPLE <-[]- (n7) (n1) ~{2,} (n7) RETURN n1.k",
                "",
            ),
            // The loop, then the edge from node 1.
            (
                "MATCH (n11), ANY SHORTEST (n12) (~[]~> (n11)) (n12) - RETURN n11.k",
                "3",
            ),
            (
                "MATCH (n11), ANY SHORTEST (n12) (~[]~> (n12)) (n11) - RETURN n11.k",
                "3",
            ),
            // Only the other path pattern makes the two names one node.
            (
                "MATCH (n213) (n209), ANY SHORTEST (n209) ~[]~ (n213) -> RETURN n209",
                "!42000",
            ),
            (
                "MATCH (n209) (n213), ANY SHORTEST (n209) ~[]~ (n213) -> RETURN n209",
                "!42000",
            ),
            (
                "MATCH (n183) (n180), ANY -> ((n183) <-) (n180) RETURN n180",
                "!42000",
            ),
            (
                "MATCH (n180) (n183), ANY -> ((n183) <-) (n180) RETURN n180",
                "!42000",
            ),
            (
                "MATCH (n2760) (n2761), -[]-> (n2761) <-[]-> (n2760) \
                 KEEP SHORTEST 2 SIMPLE GROUPS RETURN n2760",
                "!42000",
            ),
            (
                "MATCH (n2761) (n2760), -[]-> (n2761) <-[]-> (n2760) \
                 KEEP SHORTEST 2 SIMPLE GROUPS RETURN n2760",
                "!42000",
            ),
            // The same search with a name of its own, joined afterwards.
            (
                "MATCH (n213) (n209), ANY SHORTEST (n209) ~[]~ (x) -> WHERE x = n213 \
                 RETURN n209.k",
                "",
            ),
            // `?` and a quantifier say nothing outside themselves.
            (
                "MATCH (m) MATCH ANY (a) ((a) (m) -[]->)? (b) RETURN m.k",
                "!42000",
            ),
        ],
    );
}

/// Rmp #614. The shortest path from node 1 to node 3 is edge 3, which does
/// not pass node 2.
#[test]
fn a_selection_shares_only_its_end_nodes() {
    let refused = [
        // Another path pattern, in both orders.
        "MATCH ALL SHORTEST (a {k: 1})-[]->{0,1}(m)-[]->(b {k: 3}), (m:B) RETURN m.k",
        "MATCH (m:B), ALL SHORTEST (a {k: 1})-[]->{0,1}(m)-[]->(b {k: 3}) RETURN m.k",
        "MATCH ANY (a)-[]->(m)-[]->(b), (m:B) RETURN m.k",
        "MATCH REPEATABLE ELEMENTS ANY (a)-[e]->(b), ()-[e]->(c) RETURN b.k",
        "MATCH ANY (a)-[]->(m)-[]->(b), ANY (c)-[]->(m)-[]->(d) RETURN m.k",
        "MATCH ANY (a)-[]->(m)-[]->(b), ANY (m)-[]->(d) RETURN m.k",
        "MATCH (a)-[]->(m)-[]->(b), (m)-[]->(d) KEEP ANY SHORTEST RETURN m.k",
        // The path matcher.
        "MATCH ANY SHORTEST (a) (-[]-> | -[]->) (m) (-[]-> | -[]->) (b), (m:B) RETURN m.k",
        "MATCH ANY SHORTEST ((x)-[]->() | ()-[]->(x)), (x:B) RETURN x.k",
        // Another name of the shared node.
        "MATCH (m:B) MATCH ANY SHORTEST (a)-[]->(q) (m)-[]->(b) RETURN m.k",
        // The other path pattern says that it is the first node, not this one.
        "OPTIONAL MATCH (a) (m), ANY SHORTEST (a) ~[]~> (m) <-[]- RETURN m.k",
        "MATCH (a) (m) MATCH ANY SHORTEST (a) ~[]~> (m) <-[]- RETURN m.k",
        // The operands differ in their first node.
        "MATCH (m:B) MATCH ANY ((m)-[]->(b) | (a)-[]->(m)) RETURN m.k",
        // A statement before.
        "MATCH (m:B) MATCH ALL SHORTEST (a {k: 1})-[]->{0,1}(m)-[]->(b {k: 3}) RETURN m.k",
        "MATCH (m:B) OPTIONAL MATCH ANY (a)-[]->(m)-[]->(b) RETURN m.k",
        "MATCH ()-[e:Y]->() MATCH ANY (a)-[e]->(b) RETURN e.w",
        "MATCH (n:B) RETURN COLLECT_LIST(n) AS l NEXT FOR m IN l \
         MATCH ANY (a)-[]->(m)-[]->(b) RETURN m.k",
        "MATCH (n:B) LET m = n MATCH ANY (a)-[]->(m)-[]->(b) RETURN m.k",
        "MATCH (m) FILTER EXISTS {ANY (a)-[]->(m)-[]->(b)} RETURN m.k",
        "MATCH (m) RETURN VALUE {MATCH ANY (a)-[]->(m)-[]->(b) RETURN COUNT(*)}",
    ];
    let (_d, e) = db();
    for text in refused {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let error = rows_in(&mut tx, text, &Params::new()).expect_err(text);
        assert_eq!(error.code(), "42000", "{text}");
        let name = ["'m' ", "'x' ", "'e' ", "'q' "];
        let error = error.to_string();
        assert!(name.iter().any(|n| error.contains(n)), "{text}: {error}");
        assert!(
            error.contains("only the variables of its end nodes"),
            "{text}: {error}"
        );
    }
    check(&[
        // Selected first, then joined: the shortest path is edge 3, and `x`
        // is its first node.
        (
            "MATCH ALL SHORTEST (a {k: 1})-[]->{0,1}(x)-[]->(b {k: 3}) MATCH (x:B) RETURN x.k",
            "",
        ),
        (
            "MATCH ALL SHORTEST (a {k: 1})-[]->{0,1}(x)-[]->(b {k: 3}) MATCH (x:A) RETURN x.k",
            "1",
        ),
        (
            "MATCH ALL SHORTEST (a {k: 1})-[]->{0,1}(x)-[]->(b {k: 3}), (m:B) WHERE x = m \
             RETURN m.k",
            "",
        ),
        (
            "MATCH (m:A) MATCH ALL SHORTEST (a {k: 1})-[]->{0,1}(x)-[]->(b {k: 3}) WHERE x = m \
             RETURN m.k",
            "1",
        ),
        (
            "MATCH (m:B) MATCH ALL SHORTEST (a {k: 1})-[]->{0,1}(x)-[]->(b {k: 3}) WHERE x = m \
             RETURN m.k",
            "",
        ),
        // The name stands beside an inner node that is also an end node.
        (
            "MATCH ANY <-[:X]- (b) ((m)-[:X]->) (b), (m) RETURN m.k",
            "1",
        ),
        (
            "MATCH (m:A) MATCH ALL SHORTEST <-[:X]- (b) (m)-[:X]->{1,} (b) RETURN b.k",
            "1",
        ),
        (
            "MATCH (m:A) MATCH REPEATABLE ELEMENTS ANY (a)-[:X]->(b)-[:X]->(c) (a) (m) \
             RETURN m.k",
            "1",
        ),
        (
            "MATCH (m:B) MATCH ANY ((m)-[:X]->(b) | (m)-[:U]->(b)) RETURN b.k",
            "3",
        ),
        // The end nodes, in both orders, under every name and from before.
        (
            "MATCH ALL SHORTEST (a {k: 1})-[e]->{1,2}(b), (b:C) RETURN SIZE(e)",
            "1",
        ),
        (
            "MATCH (b:C), ALL SHORTEST (a {k: 1})-[e]->{1,2}(b) RETURN SIZE(e)",
            "1",
        ),
        (
            "MATCH (a:A), (c:C) MATCH ALL SHORTEST (a)-[e]->{1,2}(b) (c) RETURN SIZE(e)",
            "1",
        ),
        (
            "MATCH (a:A), (b:C), (c:C) MATCH ANY SHORTEST (a)-[e]->{1,2}(b) (c) RETURN SIZE(e)",
            "1",
        ),
        (
            "MATCH (c:C), ANY SHORTEST (a:A) (-[e]-> | -[e]->){1,2} (b) (c) RETURN SIZE(e)",
            "1",
        ),
        // An end node that is also between the ends.
        (
            "MATCH (a:A) MATCH ANY SHORTEST (a)-[:X]->(a)-[:Y]->(b) RETURN a.k, b.k",
            "1, 3",
        ),
        // A variable that nothing else uses, or that a later clause uses.
        (
            "MATCH ALL SHORTEST (a {k: 1})-[:X]->(m)-[:X]->(b {k: 3}) RETURN m.k",
            "2",
        ),
        (
            "MATCH ALL SHORTEST (a {k: 1})-[:X]->(m)-[:X]->(b {k: 3}) MATCH (m:B) RETURN m.k",
            "2",
        ),
        // A prefix that chooses nothing.
        (
            "MATCH ALL (a {k: 1})-[:X]->(m)-[:X]->(b {k: 3}), (m:B) RETURN m.k",
            "2",
        ),
        (
            "MATCH (m:B) MATCH TRAIL (a {k: 1})-[]->(m)-[]->(b {k: 3}) RETURN m.k",
            "2",
        ),
        (
            "MATCH (m:B) MATCH ((a {k: 1})-[]->(m)-[]->(b {k: 3}) | (a {k: 2})-[]->(m)-[]->(b)) \
             RETURN m.k",
            "2",
        ),
    ]);
}
