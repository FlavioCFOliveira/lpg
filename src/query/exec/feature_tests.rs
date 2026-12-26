//! Tests of the features of GQL that combine rows (rmp #544 to #569, #581,
//! #584, #589): composite queries, grouping and sort keys, percentiles,
//! binding tables, nested calls, definitions and group variables.
//!
//! A case is a text and its rows, worked out by hand from the rule of the
//! task. [`check`] runs each one in memory, with a quota that no operator
//! can work in, and with a switch to the sorted mode before the first and
//! the second row: the four must give those rows.

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::bounds_tests::isolated;
use super::spill_ops_tests::support_spill::{MEMORY, Mode, at, install, quota, spied, tmp_names};
use super::tests::support::{rows, session};
use super::{Params, collect, explain, run};
use crate::storage::engine::Engine;
use crate::test_support::{child, lpg_test};
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::Value;
use crate::types::lexical::lexical;

const PEOPLE: &str = "INSERT (a:P {name: 'a', x: 1, city: 'L'}), (b:P {name: 'b', x: 2, \
     city: 'L'}), (c:P {name: 'c', x: 3, city: 'M'}), (d:P {name: 'd', x: 4}), \
     (a)-[:KNOWS {w: 1}]->(b), (a)-[:KNOWS {w: 2}]->(c), (b)-[:KNOWS {w: 3}]->(c), \
     (c)-[:LIVES]->(:T {name: 't'})";

const CHAIN: &str = "INSERT (:Step {step: 0})-[:LINK {k: 1}]->(:Step {step: 1})-[:LINK {k: 2}]->\
     (:Step {step: 2})-[:LINK {k: 3}]->(:Step {step: 3})-[:LINK {k: 4}]->(:Step {step: 4})\
     -[:LINK {k: 5}]->(:Step {step: 5})";

/// The rows of the last of `texts` (separated by ` ;; `), run in one
/// transaction that is rolled back, or its GQLSTATUS.
pub(super) fn outcome(
    e: &Engine,
    texts: &str,
    params: &Params,
    mode: Mode,
    ordered: bool,
) -> String {
    install(e, mode);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut last = Ok(Vec::new());
    for text in texts.split(" ;; ") {
        last = run(text, &mut tx, &session(), params).and_then(|mut c| collect(&mut c, &mut tx));
        if last.is_err() {
            break;
        }
    }
    drop(tx);
    spied();
    let shown = match last {
        Err(err) => err.code().to_string(),
        Ok(rows) => {
            let mut rows: Vec<String> = rows
                .iter()
                .map(|r| r.iter().map(lexical).collect::<Vec<_>>().join(", "))
                .map(|r| if r.is_empty() { "()".to_string() } else { r })
                .collect();
            if !ordered {
                rows.sort();
            }
            rows.join("; ")
        }
    };
    // A binding table in a result keeps its file until it is dropped.
    assert!(
        tmp_names(e).is_empty(),
        "{texts} {mode:?}: spill files left"
    );
    shown
}

/// Fails with every case whose rows differ from the expected ones in some
/// mode. Rows are compared in order when the text's last clause sorts them.
pub(super) fn check_with(e: &Engine, params: &Params, cases: &[(&str, &str)]) {
    let mut wrong = Vec::new();
    for (text, want) in cases {
        let ordered = want.starts_with('>');
        let want = want.trim_start_matches('>').trim();
        for mode in [MEMORY, quota(0), at(1), at(2)] {
            let got = outcome(e, text, params, mode, ordered);
            if got != want {
                wrong.push(format!("{text}\n  {mode:?}\n  got  {got}\n  want {want}"));
                break;
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} cases:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

pub(super) fn check(e: &Engine, cases: &[(&str, &str)]) {
    check_with(e, &Params::new(), cases);
}

fn ints(n: impl IntoIterator<Item = i64>) -> Value {
    Value::List(n.into_iter().map(Value::Int).collect::<Vec<_>>().into())
}

/// rmp #552: the multisets of the task, columns by name, equal rows, scope
/// and place of a composite query.
#[test]
fn composite_queries() {
    let (_d, e) = db();
    rows(&e, PEOPLE);
    let l = "FOR x IN [1, 1, 2] RETURN x";
    let r = "FOR x IN [1, 3] RETURN x";
    let none = "FOR x IN [] RETURN x";
    let of = |op: &str, a: &str, b: &str| format!("{a} {op} {b}");
    for (op, want) in [
        ("UNION", "1; 2; 3"),
        ("UNION DISTINCT", "1; 2; 3"),
        ("UNION ALL", "1; 1; 1; 2; 3"),
        ("EXCEPT", "2"),
        ("EXCEPT DISTINCT", "2"),
        ("EXCEPT ALL", "1; 2"),
        ("INTERSECT", "1"),
        ("INTERSECT DISTINCT", "1"),
        ("INTERSECT ALL", "1"),
        ("OTHERWISE", "1; 1; 2"),
    ] {
        check(&e, &[(&of(op, l, r), want)]);
    }
    check(
        &e,
        &[
            (&of("OTHERWISE", none, r), "1; 3"),
            (&of("EXCEPT", none, r), ""),
            (&of("UNION", none, l), "1; 2"),
            (&of("INTERSECT ALL", l, l), "1; 1; 2"),
            (
                "RETURN 1 AS a, 2 AS b UNION ALL RETURN 3 AS b, 4 AS a",
                "1, 2; 4, 3",
            ),
            ("RETURN 1 AS a UNION RETURN 1 AS b", "42000"),
            ("RETURN 1 AS a UNION RETURN 1 AS a, 2 AS b", "42000"),
            // From the left: from the right it would give 1.
            (
                "RETURN 1 AS a EXCEPT RETURN 1 AS a EXCEPT RETURN 1 AS a",
                "",
            ),
            // Another operator needs braces.
            (
                "{ RETURN 1 AS a UNION ALL RETURN 1 AS a } EXCEPT RETURN 1 AS a",
                "",
            ),
            (
                "RETURN 1 AS a UNION ALL { RETURN 1 AS a EXCEPT RETURN 1 AS a }",
                "1",
            ),
            (
                "{ RETURN 1 AS a UNION RETURN 1 AS a } UNION ALL RETURN 1 AS a",
                "1; 1",
            ),
            // Not distinct: null is null, and 1 is 1.0.
            ("RETURN NULL AS a UNION RETURN NULL AS a", "NULL"),
            ("RETURN 1 AS a INTERSECT RETURN 1.0 AS a", "1"),
            ("RETURN 1 AS a EXCEPT ALL RETURN 1E0 AS a", ""),
            // The page belongs to its operand.
            (
                "FOR x IN [1, 2, 3] RETURN x ORDER BY x LIMIT 1 UNION ALL \
                 FOR x IN [1, 2, 3] RETURN x ORDER BY x DESC LIMIT 1",
                "1; 3",
            ),
            // The error of an operand after rows were read.
            (
                "FOR x IN [1, 2, 3] RETURN x EXCEPT FOR x IN [1, 0] RETURN 1 / x AS x",
                "22012",
            ),
            (
                "FOR x IN [1, 0] RETURN 1 / x AS x UNION FOR x IN [1, 2, 3] RETURN x",
                "22012",
            ),
            // Where a query can stand.
            (
                "MATCH (p:P) CALL (p) { MATCH (p)-[:KNOWS]->(q) RETURN q.x AS y UNION ALL \
                 RETURN p.x * 10 AS y } RETURN p.x AS x, y",
                "1, 10; 1, 2; 1, 3; 2, 20; 2, 3; 3, 30; 4, 40",
            ),
            (
                "MATCH (p:P) WHERE EXISTS { MATCH (p)-[:KNOWS]->(q) RETURN q.x AS y INTERSECT \
                 RETURN 2 AS y } RETURN p.x AS x",
                "1",
            ),
            (
                "FOR i IN [1, 2] RETURN i, VALUE { FOR x IN [1] RETURN x EXCEPT RETURN i AS x } \
                 AS v",
                "1, NULL; 2, 1",
            ),
            (
                "FOR i IN [1, 2] RETURN i NEXT RETURN i UNION ALL RETURN i * 10 AS i",
                "1; 10; 2; 20",
            ),
            (
                "FOR i IN [1, 2] RETURN i NEXT RETURN SUM(i) AS s UNION ALL RETURN COUNT(*) AS s",
                "2; 3",
            ),
        ],
    );
}

/// A chain of 2 to 6 operands, and how often each of the five rows is in its
/// result.
fn drawn_chain(rng: &mut ChaCha8Rng, depth: u32) -> (String, [u32; 5]) {
    // The rows of one place are not distinct.
    const TEXTS: [&[&str]; 5] = [
        &["NULL"],
        &["1", "1E0", "1.0"],
        &["2", "2E0"],
        &["'a'"],
        &["[1]", "[1E0]"],
    ];
    const OPS: [&str; 7] = [
        " UNION ",
        " UNION ALL ",
        " EXCEPT ",
        " EXCEPT ALL ",
        " INTERSECT ",
        " INTERSECT ALL ",
        " OTHERWISE ",
    ];
    let op = rng.random_range(0..7);
    let mut text = String::new();
    let mut have = [0u32; 5];
    for i in 0..rng.random_range(2..7) {
        let mut right = [0u32; 5];
        let operand = if depth < 2 && rng.random_range(0..4) == 0 {
            let (t, rows) = drawn_chain(rng, depth + 1);
            right = rows;
            format!("{{ {t} }}")
        } else {
            let mut list = Vec::new();
            for _ in 0..rng.random_range(0..7) {
                let k = rng.random_range(0..5);
                right[k] += 1;
                list.push(TEXTS[k][rng.random_range(0..TEXTS[k].len())]);
            }
            format!("FOR x IN [{}] RETURN x", list.join(", "))
        };
        if i > 0 {
            text += OPS[op];
        }
        text += &operand;
        let empty = have == [0; 5];
        for (m, n) in have.iter_mut().zip(right) {
            *m = match op {
                _ if i == 0 => n,
                0 => (*m + n).min(1),
                1 => *m + n,
                2 => u32::from(*m > 0 && n == 0),
                3 => m.saturating_sub(n),
                4 => u32::from(*m > 0 && n > 0),
                5 => (*m).min(n),
                _ if empty => n,
                _ => *m,
            };
        }
    }
    (text, have)
}

lpg_test! {
    /// rmp #552: chains of each set operator, and chains of them in braces as
    /// operands, against counts of each row.
    fn chains_of_set_operators_follow_the_counts(ctx) {
        let (_d, e) = db();
        let mut rng = ctx.stream("chains");
        for _ in 0..150 {
            let (text, have) = drawn_chain(&mut rng, 0);
            for mode in [MEMORY, quota(0), at(1), at(3)] {
                let got = outcome(&e, &text, &Params::new(), mode, false);
                let mut counts = [0u32; 5];
                for v in got.split("; ").filter(|v| !v.is_empty()) {
                    counts[match v {
                        "NULL" => 0,
                        "1" | "1.0" => 1,
                        "2" | "2.0" => 2,
                        "'a'" => 3,
                        v if v.starts_with('[') => 4,
                        v => panic!("{text} {mode:?}: {v}"),
                    }] += 1;
                }
                assert_eq!(counts, have, "{text}\n{mode:?}: {got}");
            }
        }
    }
}

/// rmp #552: one composite query has one operator (`clauses/union/Union3.feature`
/// of the openCypher TCK). `NEXT`, braces and a subquery start another one.
#[test]
fn different_operators_need_braces() {
    let (_d, e) = db();
    let ops = [
        "UNION",
        "UNION ALL",
        "EXCEPT",
        "EXCEPT ALL",
        "INTERSECT",
        "INTERSECT ALL",
        "OTHERWISE",
    ];
    let one = "RETURN 1 AS a";
    let fails = |text: &str| {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        match explain(text, &mut tx, &session(), &Params::new()) {
            Ok(_) => String::new(),
            Err(e) => format!("{} {}", e.code(), e.position().map_or(0, |p| p.column)),
        }
    };
    for a in ops {
        for b in ops {
            // At the operator that differs.
            let at = format!("{one} {a} {one} {a} {one} ");
            let want = match a == b {
                true => String::new(),
                false => format!("42000 {}", at.len() + 1),
            };
            assert_eq!(fails(&format!("{at}{b} {one}")), want);
            for text in [
                format!("{{ {one} {a} {one} }} {b} {one}"),
                format!("{one} {a} {{ {one} {b} {one} }}"),
                format!("{one} {a} {one} NEXT RETURN a {b} {one}"),
                format!("{one} {a} RETURN VALUE {{ {one} {b} {one} LIMIT 1 }} AS a"),
                format!("{one} {a} CALL {{ {one} {b} {one} }} RETURN a"),
            ] {
                assert_eq!(fails(&text), "", "{text}");
            }
        }
    }
    // Without a quantifier it is `DISTINCT`.
    for op in ["UNION", "EXCEPT", "INTERSECT"] {
        let text = format!("{one} {op} {one} {op} DISTINCT {one} {op} {one}");
        assert_eq!(fails(&text), "", "{text}");
    }
}

/// rmp #552: a chain of 1 000 operands of each operator, and of operands that
/// are composite queries of another one, in memory and spilled, on the stack of
/// a request; the limit of a chain.
#[test]
fn chains_of_a_thousand_operands() {
    let test = child::test_path(module_path!(), "chains_of_a_thousand_operands");
    isolated(&test, || {
        let (_d, e) = db();
        let chain = |op: &str, first: &str, next: &str, n: usize| {
            first.to_string() + &format!(" {op} {next}").repeat(n - 1)
        };
        let one = "RETURN 1 AS x";
        let many = "FOR x IN $many RETURN 1 AS x";
        let none = "FOR x IN [] RETURN x";
        let one_of_two = "{ FOR x IN [1, 2] RETURN 1 AS x EXCEPT ALL RETURN 1 AS x }";
        let none_of_two = "{ RETURN 1 AS x EXCEPT ALL RETURN 1 AS x }";
        let many_and_one = "{ FOR x IN $many RETURN 1 AS x UNION ALL RETURN 1 AS x }";
        let mut params = Params::new();
        params.insert("many".into(), ints(0..40));
        let count = |text: &str, mode| {
            let got = outcome(&e, text, &params, mode, false);
            let rows: Vec<&str> = got.split("; ").filter(|r| !r.is_empty()).collect();
            assert!(rows.iter().all(|r| *r == "1"), "{got}");
            rows.len()
        };
        for mode in [MEMORY, quota(0), at(1)] {
            for (op, first, next, operands, want) in [
                ("UNION ALL", one, one, 1_000, 1_000),
                ("UNION", one, one, 1_000, 1),
                ("EXCEPT ALL", many, one, 40, 1),
                ("EXCEPT ALL", many, one, 1_000, 0),
                ("EXCEPT ALL", many, none, 1_000, 40),
                ("EXCEPT", many, none, 1_000, 1),
                ("INTERSECT ALL", many, many, 1_000, 40),
                ("INTERSECT", many, one, 1_000, 1),
                ("OTHERWISE", none, none, 1_000, 0),
                ("OTHERWISE", none, one, 1_000, 1),
                // 500 of EXCEPT ALL, and 499 of UNION ALL between them.
                ("UNION ALL", one_of_two, one_of_two, 500, 500),
                ("OTHERWISE", none_of_two, one_of_two, 500, 1),
                ("INTERSECT ALL", many_and_one, many, 500, 40),
                ("EXCEPT ALL", many_and_one, one_of_two, 40, 2),
            ] {
                assert_eq!(
                    count(&chain(op, first, next, operands), mode),
                    want,
                    "{op} {first} {mode:?}"
                );
            }
        }
        assert_eq!(count(&chain("UNION ALL", one, one, 4_096), MEMORY), 4_096);
        let over = chain("UNION ALL", one, one, 4_097);
        assert_eq!(outcome(&e, &over, &params, MEMORY, false), "42001");
    });
}

/// The columns of a row of the plan of `text`.
fn width(e: &Engine, text: &str) -> usize {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let p = super::prepare(text, &mut tx, &session(), &Params::new()).unwrap();
    p.plan.width
}

/// A chain of set operators needs work in proportion to its operands: the
/// columns of a row, which every operator copies, do not grow with them.
#[test]
fn a_row_of_a_long_chain_has_the_columns_of_a_short_one() {
    let (_d, e) = db();
    for operand in [
        "RETURN 1 AS x",
        "MATCH (a:P)-[e]->(b) WHERE a.x > 1 RETURN b.x + e.w AS x ORDER BY a.x LIMIT 2",
        "MATCH (a)-[e]->{1,2}(b) LET k = COUNT(e) RETURN k AS x",
        "MATCH (a) RETURN VALUE { MATCH (a)-[f]->(c) RETURN MAX(c.x) AS m } AS x",
        "FOR i IN [1, 2] CALL (i) { MATCH (a:P {x: i}) RETURN a.x AS v LIMIT 1 } RETURN SUM(v) AS x",
        "{ RETURN 1 AS x UNION RETURN 2 AS x }",
        "{ MATCH (p:P) RETURN p.x AS y, p.city AS c NEXT RETURN c, SUM(y) AS x GROUP BY c NEXT RETURN x }",
    ] {
        let chain = |n: usize| vec![operand; n].join(" UNION ALL ");
        let short = width(&e, &chain(30));
        assert_eq!(width(&e, &chain(300)), short, "{operand}");
    }
    // The names of the variables do not matter.
    let named = |n: usize| {
        let operand =
            |i| format!("MATCH (a{i}:P)-[e{i}]->(b{i}) LET v{i} = b{i}.x RETURN v{i} AS x");
        (0..n)
            .map(operand)
            .collect::<Vec<_>>()
            .join(" INTERSECT ALL ")
    };
    assert_eq!(width(&e, &named(300)), width(&e, &named(3)));
    // Two kinds of operand in turn.
    let two = |n: usize| {
        vec!["{ MATCH (a:P) RETURN a.x AS x EXCEPT ALL FOR i IN [1] RETURN i AS x }"; n]
            .join(" UNION ")
    };
    assert_eq!(width(&e, &two(150)), width(&e, &two(20)));
}

/// What the binder knows of a variable of one operand does not hold for the
/// variable of the same name, in the same column, in a later one: a group
/// variable, its elements, and a plain value.
#[test]
fn a_name_of_two_operands_is_two_variables() {
    let (_d, e) = db();
    rows(&e, CHAIN);
    let kinds = [
        ("MATCH (a {step: 0})-[e]->{2}(b) RETURN SUM(e.k) AS x", "3"),
        ("MATCH (a {step: 1})-[z]->{2}(e) RETURN e.step AS x", "3"),
        (
            "MATCH (a {step: 0}) ((e)-[z]->(b)){2} RETURN SUM(e.step) + SUM(z.k) AS x",
            "4",
        ),
        (
            "LET e = 5 RETURN CASE WHEN e = 5 THEN 1 ELSE 0 END AS x",
            "1",
        ),
        ("FOR e IN [10, 20] RETURN SUM(e) AS x", "30"),
        ("LET e = [7, 8] FOR z IN e RETURN SUM(z) AS x", "15"),
        ("LET e = {k: 6} RETURN e.k AS x", "6"),
    ];
    let none = Params::new();
    for (text, want) in kinds {
        assert_eq!(outcome(&e, text, &none, MEMORY, false), want, "{text}");
    }
    for (first, x) in kinds {
        for (second, y) in kinds {
            let mut operands = vec!["RETURN 0 AS x"; 20];
            operands.extend([first, second]);
            let mut want = vec!["0"; 20];
            want.extend([x, y]);
            want.sort_unstable();
            for mode in [MEMORY, quota(0)] {
                let got = outcome(&e, &operands.join(" UNION ALL "), &none, mode, false);
                assert_eq!(got, want.join("; "), "{first}\n{second}\n{mode:?}");
            }
        }
    }
}

/// The plan of each operand has the names of its own variables, in a nested
/// chain and in a subquery too, and so has what follows the chain.
#[test]
fn explain_names_the_variables_of_each_operand() {
    fn scans(d: &crate::query::plan::Description, out: &mut Vec<String>) {
        if d.name == "NodeByLabelScan" || d.name == "AllNodesScan" {
            out.push(d.details.clone());
        }
        d.children.iter().for_each(|c| scans(c, out));
    }
    let (_d, e) = db();
    let text = "MATCH (z:P) CALL { \
                MATCH (a:P) RETURN a.x AS x \
                UNION ALL MATCH (b:P) RETURN b.x AS x \
                UNION ALL { MATCH (c:P) RETURN c.x AS x \
                    UNION ALL MATCH (d:P) RETURN d.x AS x \
                    UNION ALL MATCH (e:P) RETURN e.x AS x } \
                UNION ALL RETURN VALUE { MATCH (f:P) RETURN COUNT(f.x) AS n } AS x \
                } MATCH (g:P) RETURN x, z.x + g.x AS y";
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let p = super::prepare(text, &mut tx, &session(), &Params::new()).unwrap();
    let mut got = Vec::new();
    scans(&p.plan.describe(), &mut got);
    let mut names: Vec<String> = got
        .iter()
        .map(|d| d.chars().filter(char::is_ascii_lowercase).take(1).collect())
        .collect();
    names.sort();
    assert_eq!(names.concat(), "abcdefgz", "{got:?}");
}

/// The elements of a group variable of the rows before a chain have a column in
/// each operand, which a variable of another operand can have too.
#[test]
fn an_outer_group_variable_keeps_its_elements_in_each_operand() {
    let (_d, e) = db();
    rows(&e, CHAIN);
    let chain = "MATCH (a {step: 0})-[e]->{2}(b) CALL (e) { \
                 RETURN SUM(e.k) AS x \
                 UNION ALL RETURN SUM(e.k * 10) AS x \
                 UNION ALL MATCH ({step: 3})-[f]->(c) RETURN SUM(e.k + f.k) AS x \
                 UNION ALL MATCH ({step: 4})-[g]->(c) LET h = 1 RETURN SUM(e.k + g.k + h) AS x \
                 } RETURN x";
    for mode in [MEMORY, quota(0)] {
        let got = outcome(&e, chain, &Params::new(), mode, false);
        assert_eq!(got, "11; 15; 3; 30", "{mode:?}");
    }
}

lpg_test! {
    /// The operands of a long chain, which share columns, give the rows that
    /// each of them gives alone.
    fn operands_that_share_columns_do_not_mix(ctx) {
        const OPERANDS: [&str; 18] = [
            "RETURN # AS x",
            "RETURN NULL AS x",
            "FOR i IN [#, 2, NULL] RETURN i AS x",
            "FOR i IN [#, 2] LET j = i * 2 RETURN j AS x",
            "FOR i IN [[1, #], [], [3]] FOR j IN i WITH OFFSET k RETURN j + k AS x",
            "MATCH (a:P) WHERE a.x > # RETURN a.name AS x",
            "MATCH (a:P)-[e:KNOWS]->(b) WHERE e.w <> # RETURN b.name AS x",
            "MATCH (a:P)<-[e:KNOWS]-(b) RETURN COUNT(b) + # AS x",
            "MATCH (a) OPTIONAL MATCH (a)-[e]->(b {x: #}) RETURN b.name AS x",
            "MATCH (a:P {x: 1})-[e]->{1,2}(b) RETURN SUM(e.w) + # AS x",
            "MATCH p = ANY SHORTEST (a {x: 1})-[e]->*(b) RETURN PATH_LENGTH(p) AS x",
            "MATCH (a:P) RETURN VALUE { MATCH (a)-[e]->(b) RETURN COUNT(b) + # AS n } AS x",
            "MATCH (a:P) WHERE EXISTS { MATCH (a)-[e]->(b {x: #}) } RETURN a.x AS x",
            "MATCH (a) CALL (a) { MATCH (a)-[e]->(b) RETURN MAX(b.x) AS m } RETURN m AS x",
            "{ MATCH (a:P) RETURN a.city AS c, SUM(a.x) AS s GROUP BY c NEXT RETURN s + # AS x }",
            "{ FOR i IN [1, #] RETURN i AS x EXCEPT ALL RETURN 1 AS x }",
            "{ VALUE i = # RETURN i + 1 AS x }",
            "FOR r IN TABLE { MATCH (a:P) RETURN a.x AS b } RETURN r.b AS x",
        ];
        let (_d, e) = db();
        rows(&e, PEOPLE);
        let mut rng = ctx.stream("chains");
        let none = Params::new();
        for _ in 0..12 {
            let n = rng.random_range(18..60);
            let operands: Vec<String> = (0..n)
                .map(|_| {
                    let o = OPERANDS[rng.random_range(0..OPERANDS.len())];
                    o.replace('#', &rng.random_range(0..4).to_string())
                })
                .collect();
            let mut want: Vec<String> = Vec::new();
            for o in &operands {
                let got = outcome(&e, o, &none, MEMORY, false);
                want.extend(got.split("; ").filter(|r| !r.is_empty()).map(str::to_string));
            }
            want.sort();
            let text = operands.join(" UNION ALL ");
            for mode in [MEMORY, quota(0), at(1)] {
                assert_eq!(outcome(&e, &text, &none, mode, false), want.join("; "), "{text}\n{mode:?}");
            }
        }
    }
}

/// The operators of the plan of `text`.
pub(super) fn operators(e: &Engine, text: &str) -> Vec<String> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let d = explain(text, &mut tx, &session(), &Params::new()).unwrap();
    let mut out = Vec::new();
    let mut stack = vec![&d];
    while let Some(x) = stack.pop() {
        out.push(x.name.clone());
        stack.extend(x.children.iter());
    }
    out
}

/// rmp #552: the names of the set operators in a plan (TS-20).
#[test]
fn explain_names_the_set_operators() {
    let (_d, e) = db();
    for (op, name) in [
        ("UNION ALL", "Union"),
        ("EXCEPT", "Except"),
        ("EXCEPT ALL", "ExceptAll"),
        ("INTERSECT", "Intersect"),
        ("INTERSECT ALL", "IntersectAll"),
        ("OTHERWISE", "Otherwise"),
    ] {
        let names = operators(&e, &format!("RETURN 1 AS a {op} RETURN 2 AS a"));
        assert!(names.iter().any(|n| n == name), "{op}: {names:?}");
        assert!(!names.iter().any(|n| n == "Distinct"), "{op}: {names:?}");
    }
    let names = operators(&e, "RETURN 1 AS a UNION RETURN 2 AS a");
    for name in ["Union", "Distinct"] {
        assert!(names.iter().any(|n| n == name), "{names:?}");
    }
}

/// rmp #547: `GROUP BY`, sort keys, and the place of null.
#[test]
fn groups_and_sort_keys() {
    let (_d, e) = db();
    rows(&e, PEOPLE);
    check(
        &e,
        &[
            // GQ15.
            (
                "FOR x IN [1, 2, 1, NULL, NULL] RETURN x, COUNT(*) AS k GROUP BY x",
                "1, 2; 2, 1; NULL, 2",
            ),
            (
                "FOR x IN [1, 2, 1] RETURN x + 1 AS y, COUNT(*) AS k GROUP BY x",
                "2, 2; 3, 1",
            ),
            ("FOR x IN [1, 2, 1] RETURN COUNT(*) AS k GROUP BY x", "1; 2"),
            (
                "FOR x IN [1, 2] LET y = 1 RETURN x, COUNT(*) AS k GROUP BY y",
                "42000",
            ),
            (
                "MATCH (p:P) LET c = p.city RETURN c, COUNT(*) AS k GROUP BY c",
                "'L', 2; 'M', 1; NULL, 1",
            ),
            (
                "MATCH (p:P) RETURN p.city AS c, SUM(p.x) AS k GROUP BY c",
                "'L', 3; 'M', 3; NULL, 4",
            ),
            (
                "MATCH (p:P) RETURN p.city AS c, COUNT(*) AS k GROUP BY p.city",
                "42001",
            ),
            ("MATCH (x:None) RETURN COUNT(*) AS k GROUP BY ()", "0"),
            ("MATCH (x:None) RETURN 1 AS a GROUP BY ()", "1"),
            ("FOR x IN [1, 2] RETURN 1 AS a GROUP BY ()", "1"),
            (
                "FOR x IN [1, 2] RETURN x, COUNT(*) AS k GROUP BY ()",
                "42000",
            ),
            ("MATCH (x:None) RETURN x, COUNT(*) AS k GROUP BY x", ""),
            // Equal numbers and equal lists are one group.
            (
                "FOR x IN [1, 1.0, 1E0, 2] LET y = [x] RETURN COUNT(*) AS k GROUP BY y",
                "1; 3",
            ),
            // GA03, and the defaults of IS001.
            ("FOR x IN [3, NULL, 1] RETURN x ORDER BY x", "> 1; 3; NULL"),
            (
                "FOR x IN [3, NULL, 1] RETURN x ORDER BY x DESC",
                "> NULL; 3; 1",
            ),
            (
                "FOR x IN [3, NULL, 1] RETURN x ORDER BY x NULLS FIRST",
                "> NULL; 1; 3",
            ),
            (
                "FOR x IN [3, NULL, 1] RETURN x ORDER BY x DESC NULLS LAST",
                "> 3; 1; NULL",
            ),
            (
                "FOR x IN [3, NULL, 1] RETURN x ORDER BY x NULLS LAST",
                "> 1; 3; NULL",
            ),
            (
                "FOR x IN [3, NULL, 1] RETURN x ORDER BY x NULLS FIRST LIMIT 1",
                "> NULL",
            ),
            (
                "FOR x IN [3, NULL, 1] RETURN x ORDER BY x DESC NULLS LAST LIMIT 2",
                "> 3; 1",
            ),
            (
                "FOR x IN [3, NULL, 1] RETURN x ORDER BY x DESC OFFSET 1 LIMIT 1",
                "> 3",
            ),
            (
                "FOR x IN [3, NULL, 1] ORDER BY x NULLS FIRST LIMIT 2 RETURN x ORDER BY x NULLS FIRST",
                "> NULL; 1",
            ),
            (
                "FOR x IN [2, 1] FOR y IN [NULL, 5] RETURN x, y ORDER BY x, y DESC NULLS LAST",
                "> 1, 5; 1, NULL; 2, 5; 2, NULL",
            ),
            (
                "MATCH (p:P) RETURN p.name AS n ORDER BY p.city NULLS FIRST, p.x DESC",
                "> 'd'; 'b'; 'a'; 'c'",
            ),
            // GQ14, GQ16 and GA07.
            (
                "MATCH (p:P) ORDER BY p.city DESC NULLS LAST, p.name LIMIT 2 RETURN p.name AS n ORDER BY n",
                "> 'a'; 'c'",
            ),
            ("FOR x IN [1, 3, 2] RETURN x ORDER BY 0 - x", "> 3; 2; 1"),
            (
                "FOR x IN [1, 3, 2] RETURN 0 - x AS y ORDER BY x",
                "> -1; -2; -3",
            ),
            (
                "FOR x IN [1, 3, 2] LET z = 10 - x RETURN x ORDER BY z",
                "> 3; 2; 1",
            ),
            // A result column hides a variable of its name.
            (
                "FOR x IN [1, 3, 2] RETURN 0 - x AS x ORDER BY x",
                "> -3; -2; -1",
            ),
            (
                "MATCH (p:P) RETURN DISTINCT p.city AS c ORDER BY p.x",
                "42000",
            ),
            (
                "MATCH (p:P) RETURN DISTINCT p.city AS c ORDER BY c DESC NULLS LAST",
                "> 'M'; 'L'; NULL",
            ),
            (
                "FOR x IN [1, 3, 1, 2] RETURN DISTINCT x ORDER BY 0 - x",
                "> 3; 2; 1",
            ),
            (
                "FOR x IN [1, 3, 1, 2] RETURN DISTINCT x ORDER BY 0 - x LIMIT 1",
                "> 3",
            ),
            // GF20, and keys of groups.
            (
                "MATCH (p:P) RETURN p.city AS c, COUNT(*) AS k ORDER BY COUNT(*) DESC, c",
                "> 'L', 2; 'M', 1; NULL, 1",
            ),
            (
                "MATCH (p:P) RETURN p.city AS c ORDER BY SUM(p.x) DESC, c",
                "> NULL; 'L'; 'M'",
            ),
            (
                "MATCH (p:P) RETURN p.city AS c, COUNT(*) AS k ORDER BY p.x",
                "42000",
            ),
            (
                "FOR x IN [1, 2, 1, 2, 2] RETURN x, COUNT(*) AS k GROUP BY x ORDER BY 0 - x",
                "> 2, 3; 1, 2",
            ),
            (
                "FOR x IN [1, 2, 1, 2, 2] RETURN COUNT(*) AS k GROUP BY x ORDER BY x DESC",
                "> 3; 2",
            ),
            ("FOR x IN [1, 2] ORDER BY COUNT(*) RETURN x", "42000"),
            // A key may hold a query.
            (
                "MATCH (p:P) RETURN p.name AS n ORDER BY VALUE { MATCH (p)-[:KNOWS]->(q) \
                 RETURN COUNT(q) AS k } DESC, n",
                "> 'a'; 'b'; 'c'; 'd'",
            ),
            // SELECT.
            (
                "SELECT p.city AS c, COUNT(*) AS k FROM CURRENT_GRAPH MATCH (p:P) GROUP BY c ORDER BY COUNT(*) DESC, c DESC NULLS LAST",
                "> 'L', 2; 'M', 1; NULL, 1",
            ),
        ],
    );
}

/// rmp #563: both percentiles, `DISTINCT`, groups, null, and a `p` that
/// varies in a row that is not ranked.
#[test]
fn percentiles() {
    let (_d, e) = db();
    check(
        &e,
        &[
            (
                "FOR x IN [4, 1, 3, 2] RETURN PERCENTILE_CONT(x, 0.5E0) AS c, PERCENTILE_DISC(x, 0.5E0) AS d",
                "2.5, 2",
            ),
            (
                "FOR x IN [4, 1, 3, 2] RETURN PERCENTILE_CONT(x, 0) AS c, PERCENTILE_DISC(x, 0) AS d",
                "1.0, 1",
            ),
            (
                "FOR x IN [4, 1, 3, 2] RETURN PERCENTILE_CONT(x, 1) AS c, PERCENTILE_DISC(x, 1) AS d",
                "4.0, 4",
            ),
            // The smallest value whose share is 0.51 is the third of four.
            (
                "FOR x IN [4, 1, 3, 2] RETURN PERCENTILE_DISC(x, 0.51) AS d",
                "3",
            ),
            (
                "FOR x IN [1, 1, 1, 5] RETURN PERCENTILE_CONT(DISTINCT x, 0.5) AS c, PERCENTILE_CONT(x, 0.5) AS d",
                "3.0, 1.0",
            ),
            (
                "FOR x IN [NULL, 7, NULL] RETURN PERCENTILE_DISC(x, 0.5) AS d",
                "7",
            ),
            (
                "FOR x IN [NULL, NULL] RETURN PERCENTILE_DISC(x, 0.5) AS c, PERCENTILE_CONT(x, 0.5) AS d",
                "NULL, NULL",
            ),
            ("FOR x IN [] RETURN PERCENTILE_DISC(x, 0.5) AS d", "NULL"),
            (
                "FOR x IN [1, 2] RETURN PERCENTILE_CONT(x, 1.5) AS c",
                "22003",
            ),
            (
                "FOR x IN [1, 2] RETURN PERCENTILE_CONT(x, -0.5) AS c",
                "22003",
            ),
            (
                "FOR x IN [1, 2] RETURN PERCENTILE_CONT(x, 'a') AS c",
                "22G03",
            ),
            (
                "FOR x IN ['a', 'b'] RETURN PERCENTILE_CONT(x, 0.5) AS c",
                "22G03",
            ),
            (
                "FOR x IN [5, 1, 9] FOR g IN ['u', 'v'] RETURN g, PERCENTILE_DISC(x, 0.5) AS d GROUP BY g",
                "'u', 5; 'v', 5",
            ),
            (
                "FOR x IN [1, 2] LET p = 0.5 RETURN PERCENTILE_DISC(x, p) AS d",
                "1",
            ),
            // A `p` that varies: in a ranked row, a null one, a duplicate.
            (
                "FOR x IN [1, 2] RETURN PERCENTILE_DISC(x, x / 2E0) AS d",
                "22000",
            ),
            (
                "FOR p IN [0.5, 0.7] LET x = CASE WHEN p > 0.6 THEN NULL ELSE 1 END RETURN PERCENTILE_DISC(x, p) AS d",
                "22000",
            ),
            (
                "FOR p IN [0.5, 0.7] RETURN PERCENTILE_DISC(DISTINCT 1, p) AS d",
                "22000",
            ),
            (
                "FOR p IN [0E0, -0E0] RETURN PERCENTILE_DISC(1, p) AS d",
                "1",
            ),
        ],
    );
}

/// rmp #563: the rank is that of the exact `p`. Every whole percentage of
/// the values 10, 20, … of up to 100 rows, as a decimal, against integer
/// arithmetic, in memory and spilled.
#[test]
fn percentiles_of_every_whole_percentage() {
    let (_d, e) = db();
    let mut params = Params::new();
    params.insert("c".into(), ints(0..101));
    let mut wrong = Vec::new();
    for n in 1..=100i64 {
        params.insert("n".into(), ints(1..n + 1));
        for mode in [MEMORY, quota(0)] {
            let got = outcome(
                &e,
                "FOR c IN $c FOR i IN $n LET p = CAST(c AS DECIMAL(5, 2)) / 100 \
                 RETURN c, PERCENTILE_DISC(i * 10, p) AS d, PERCENTILE_CONT(i * 10, p) AS q \
                 GROUP BY c",
                &params,
                mode,
                false,
            );
            let rows: Vec<Vec<f64>> = got
                .split("; ")
                .map(|r| r.split(", ").map(|x| x.parse().expect(&got)).collect())
                .collect();
            assert_eq!(rows.len(), 101, "{n} {mode:?}");
            for r in rows {
                let c = r[0] as i64;
                // The least i with i / n >= c / 100.
                let disc = 10 * (1..=n).find(|i| i * 100 >= c * n).unwrap();
                // The rank from 0 is c (n - 1) / 100: the value there is
                // 10 (rank + 1), and exact when the rank is whole.
                let tenths = c * (n - 1) + 100;
                let cont = tenths as f64 / 10.0;
                let near = if tenths % 100 == 0 { 0.0 } else { 1e-12 * cont };
                if r[1] != disc as f64 || (r[2] - cont).abs() > near {
                    wrong.push(format!("{n} {mode:?}: {r:?}, not {disc} and {cont}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// rmp #563: `p` as a number of each type.
#[test]
fn a_percentile_is_the_exact_number() {
    let (_d, e) = db();
    let mut params = Params::new();
    params.insert("v".into(), ints(1..26));
    params.insert("w".into(), ints(1..102));
    check_with(
        &e,
        &params,
        &[
            ("FOR v IN $v RETURN PERCENTILE_DISC(v, 0.28) AS d", "7"),
            // The FLOAT64 and the FLOAT32 nearest to 0.28 are above it.
            ("FOR v IN $v RETURN PERCENTILE_DISC(v, 0.28E0) AS d", "8"),
            (
                "FOR v IN $v RETURN PERCENTILE_DISC(v, CAST(0.28 AS FLOAT32)) AS d",
                "8",
            ),
            // Numbers that FLOAT64 cannot tell from 0.28, 1 and 0.
            (
                "FOR v IN $v RETURN PERCENTILE_DISC(v, 0.2800000000000000000000000000000000001) AS d",
                "8",
            ),
            (
                "FOR v IN $v RETURN PERCENTILE_DISC(v, 0.2799999999999999999999999999999999999) AS d",
                "7",
            ),
            (
                "FOR v IN $v RETURN PERCENTILE_DISC(v, 1.0000000000000000000000000000000000001) AS d",
                "22003",
            ),
            (
                "FOR v IN $v RETURN PERCENTILE_DISC(v, -0.0000000000000000000000000000000000001) AS d",
                "22003",
            ),
            // 0.07 × 100 is above 7 in FLOAT64.
            ("FOR w IN $w RETURN PERCENTILE_CONT(w, 0.07) AS c", "8.0"),
            ("FOR w IN $w RETURN PERCENTILE_CONT(w, 0.29) AS c", "30.0"),
            // One number of several types is one percentile.
            (
                "FOR p IN [0.5, 0.5E0, 0.50, CAST(0.5 AS FLOAT128)] RETURN PERCENTILE_DISC(1, p) AS d",
                "1",
            ),
            (
                "FOR p IN [0, 0.0, 0E0, -0E0] RETURN PERCENTILE_CONT(2, p) AS d",
                "2.0",
            ),
            (
                "FOR p IN [1, 1.0, 1E0] RETURN PERCENTILE_DISC(1, p) AS d",
                "1",
            ),
            (
                "FOR p IN [0.28, 0.28E0] RETURN PERCENTILE_DISC(1, p) AS d",
                "22000",
            ),
        ],
    );
}

lpg_test! {
    /// rmp #563: percentiles of random groups against the sorted values.
    fn percentiles_of_random_groups(ctx) {
        let (_d, e) = db();
        let mut rng = ctx.stream("groups");
        for _ in 0..40 {
            let (mut text, mut groups) = (Vec::new(), vec![Vec::new(); 3]);
            for _ in 0..rng.random_range(1..60) {
                let (g, x) = (rng.random_range(0..3usize), rng.random_range(-9..9i64));
                if rng.random_range(0..5) == 0 {
                    text.push(format!("[{g}, NULL]"));
                    groups[g].push(None);
                } else {
                    text.push(format!("[{g}, {x}]"));
                    groups[g].push(Some(x));
                }
            }
            let cents = rng.random_range(0..=100u32);
            let p = f64::from(cents) / 100.0;
            for distinct in [false, true] {
                let word = if distinct { "DISTINCT " } else { "" };
                let text = format!(
                    "FOR r IN [{}] LET g = VALUE {{ FOR v IN r WITH OFFSET i FILTER i = 0 RETURN v }}, \
                     x = VALUE {{ FOR v IN r WITH OFFSET i FILTER i = 1 RETURN v }} \
                     RETURN g, PERCENTILE_CONT({word}x, {p}) AS c, PERCENTILE_DISC({word}x, {p}) AS d GROUP BY g",
                    text.join(", ")
                );
                let mut want = Vec::new();
                for (g, xs) in groups.iter().enumerate().filter(|(_, xs)| !xs.is_empty()) {
                    let mut xs: Vec<i64> = xs.iter().copied().flatten().collect();
                    xs.sort_unstable();
                    if distinct {
                        xs.dedup();
                    }
                    let Some(last) = xs.len().checked_sub(1) else {
                        want.push(format!("{g}, NULL, NULL"));
                        continue;
                    };
                    let at = p * last as f64;
                    let (lo, hi) = (xs[at.floor() as usize] as f64, xs[at.ceil() as usize] as f64);
                    let cont = lo + (hi - lo) * at.fract();
                    // The first whose share, in hundredths, is not below p.
                    let disc = xs.iter().enumerate()
                        .find(|(i, _)| (i + 1) * 100 >= cents as usize * xs.len())
                        .unwrap().1;
                    want.push(format!("{g}, {cont}, {disc}"));
                }
                for mode in [MEMORY, quota(0), at(1), at(7)] {
                    let got = outcome(&e, &text, &Params::new(), mode, false);
                    let got: Vec<&str> = got.split("; ").collect();
                    assert_eq!(got.len(), want.len(), "{text} {mode:?}");
                    for (g, w) in got.iter().zip(&want) {
                        let f = |s: &str| -> Vec<Option<f64>> {
                            s.split(", ").map(|x| x.parse().ok()).collect()
                        };
                        let near = f(g).iter().zip(f(w)).all(|(a, b)| match (a, b) {
                            (Some(a), Some(b)) => (a - b).abs() < 1e-9,
                            (a, b) => a.is_none() && b.is_none(),
                        });
                        assert!(near, "{text}\n{mode:?}: {g}, not {w}");
                    }
                }
            }
        }
    }
}

/// rmp #581: binding tables: their rows, positions, equality, nesting, and
/// where one may not stand.
#[test]
fn binding_tables() {
    let (_d, e) = db();
    rows(&e, PEOPLE);
    let mut params = Params::new();
    params.insert("n".into(), ints(0..3_000));
    check_with(
        &e,
        &params,
        &[
            (
                "FOR r IN TABLE { MATCH (p:P) RETURN p.x AS x } RETURN SUM(r.x) AS s",
                "10",
            ),
            (
                "FOR r IN TABLE { FOR x IN $n RETURN x } RETURN COUNT(*) AS k, SUM(r.x) AS s",
                "3000, 4498500",
            ),
            (
                "FOR r IN TABLE { FOR x IN $n RETURN x ORDER BY x DESC } WITH ORDINALITY i \
                 RETURN SUM(CASE WHEN r.x + i = 3000 THEN 0 ELSE 1 END) AS wrong",
                "0",
            ),
            (
                "FOR r IN TABLE { RETURN 1 AS b, 2 AS a } RETURN r",
                "RECORD {b: 1, a: 2}",
            ),
            // The rows of a declared type, each changed, in their order.
            (
                "TABLE t :: TABLE {x STRING(4), y DECIMAL(6, 1)} = \
                 { FOR x IN $n RETURN x AS y, CAST(x AS STRING) || '     ' AS x } \
                 FOR r IN t WITH ORDINALITY i \
                 RETURN COUNT(*) AS k, SUM(CHAR_LENGTH(r.x)) AS l, \
                 SUM(CASE WHEN CAST(r.x AS INT) + 1 = i THEN 0 ELSE 1 END) AS wrong, \
                 SUM(r.y) AS s",
                "3000, 12000, 0, 4498500.0",
            ),
            ("FOR r IN TABLE { FOR x IN [] RETURN x } RETURN r", ""),
            (
                "LET t = TABLE { FOR x IN [1, 2, 2] RETURN x } RETURN CARDINALITY(t) AS k",
                "3",
            ),
            // Content decides, and not the order of the rows or columns.
            (
                "RETURN TABLE { FOR x IN [1, 2, 2] RETURN x } = TABLE { FOR x IN [2, 1, 2] RETURN x } AS q",
                "TRUE",
            ),
            (
                "RETURN TABLE { FOR x IN [1, 2, 2] RETURN x } = TABLE { FOR x IN [2, 1, 1] RETURN x } AS q",
                "FALSE",
            ),
            (
                "RETURN TABLE { FOR x IN [1, 2] RETURN x } = TABLE { FOR x IN [1, 2] RETURN x AS y } AS q",
                "FALSE",
            ),
            (
                "RETURN TABLE { RETURN 1 AS a, 2 AS b } = TABLE { RETURN 2 AS b, 1 AS a } AS q",
                "TRUE",
            ),
            (
                "RETURN TABLE { RETURN 1 AS a } = TABLE { RETURN 1E0 AS a } AS q",
                "TRUE",
            ),
            (
                "RETURN (TABLE { RETURN 1 AS a }) < (TABLE { RETURN 2 AS a }) AS q",
                "NULL",
            ),
            // Through the operators that keep rows.
            (
                "FOR x IN [1, 2, 1] LET t = TABLE { FOR y IN [1, 2] RETURN x * y AS z } \
                 RETURN DISTINCT t NEXT RETURN COUNT(*) AS k",
                "2",
            ),
            (
                "FOR x IN [2, 1, 3] LET t = TABLE { FOR y IN [1, 2] RETURN x * y AS z } \
                 ORDER BY x FOR r IN t RETURN x, r.z AS z",
                "1, 1; 1, 2; 2, 2; 2, 4; 3, 3; 3, 6",
            ),
            (
                "FOR x IN [1, 2, 1] LET t = TABLE { RETURN x AS z } RETURN t, COUNT(*) AS k \
                 GROUP BY t NEXT FOR r IN t RETURN r.z AS z, k",
                "1, 2; 2, 1",
            ),
            (
                "FOR r IN TABLE { FOR x IN [1, 2] RETURN x, TABLE { FOR y IN [x, 5] RETURN y } AS t } \
                 FOR s IN r.t RETURN r.x AS x, s.y AS y",
                "1, 1; 1, 5; 2, 2; 2, 5",
            ),
            (
                "RETURN (TABLE { RETURN 1 AS a }) IS TYPED TABLE {a INT} AS x",
                "TRUE",
            ),
            (
                "RETURN (TABLE { RETURN 'x' AS a }) IS TYPED TABLE {a INT} AS x",
                "FALSE",
            ),
            // A result may hold one (rmp #592), and a property may not.
            ("RETURN TABLE { RETURN 1 AS a } AS t", "BINDING TABLE"),
            ("INSERT (:Q {x: TABLE { RETURN 1 AS a }})", "22G03"),
            // Graph references (GE01).
            (
                "RETURN (GRAPH CURRENT_GRAPH) = (GRAPH HOME_GRAPH) AS q",
                "TRUE",
            ),
            (
                "RETURN (GRAPH CURRENT_GRAPH) < (GRAPH HOME_GRAPH) AS x",
                "NULL",
            ),
            (
                "RETURN (GRAPH CURRENT_GRAPH) IS TYPED ANY GRAPH AS x",
                "TRUE",
            ),
            ("RETURN GRAPH CURRENT_GRAPH AS g", "GRAPH"),
            (
                "FOR i IN [1, 2] LET g = CASE i WHEN 1 THEN GRAPH CURRENT_GRAPH ELSE NULL END USE g MATCH (n) RETURN n",
                "42001",
            ),
        ],
    );
}

/// rmp #554: the scope of a nested call, `OPTIONAL CALL`, one aggregate and
/// one page per row, and writes per row.
#[test]
fn nested_calls() {
    let (_d, e) = db();
    rows(&e, PEOPLE);
    check(
        &e,
        &[
            (
                "MATCH (p:P) CALL { MATCH (p)-[:KNOWS]->(f) RETURN COUNT(f) AS k } RETURN p.name AS n, k",
                "'a', 2; 'b', 1; 'c', 0; 'd', 0",
            ),
            (
                "MATCH (p:P) CALL { MATCH (p)-[:KNOWS]->(f) RETURN f.name AS n ORDER BY n LIMIT 1 } \
                 RETURN p.name AS p, n",
                "'a', 'b'; 'b', 'c'",
            ),
            (
                "MATCH (p:P) OPTIONAL CALL { MATCH (p)-[:KNOWS]->(f) RETURN f.name AS n ORDER BY n LIMIT 1 } \
                 RETURN p.name AS p, n",
                "'a', 'b'; 'b', 'c'; 'c', NULL; 'd', NULL",
            ),
            (
                "MATCH (p:P) CALL { MATCH (p)-[:KNOWS]->(f) RETURN DISTINCT p.city AS c } RETURN p.name AS n, c",
                "'a', 'L'; 'b', 'L'",
            ),
            (
                "FOR x IN [1, 2] LET q = 5 CALL (x) { RETURN x + q AS y } RETURN y",
                "42002",
            ),
            (
                "FOR x IN [1, 2] LET q = 5 CALL (x, q) { RETURN x + q AS y } RETURN y",
                "6; 7",
            ),
            (
                "FOR x IN [1, 2] CALL () { RETURN x AS y } RETURN y",
                "42002",
            ),
            (
                "FOR x IN [1, 2] CALL () { RETURN 7 AS y } RETURN x, y",
                "1, 7; 2, 7",
            ),
            (
                "FOR x IN [1, 2] CALL (z) { RETURN 7 AS y } RETURN x, y",
                "42002",
            ),
            ("FOR x IN [1, 2] CALL { RETURN 7 AS x } RETURN x", "42000"),
            ("FOR x IN [1, 2] CALL { FOR y IN [] RETURN y } RETURN x", ""),
            (
                "FOR x IN [1, 2] CALL { CALL { RETURN x * 10 AS y } RETURN y + x AS z } RETURN z",
                "11; 22",
            ),
            (
                "FOR x IN [1, 2] CALL { FOR y IN [x, 9] RETURN y NEXT RETURN SUM(y) AS s } RETURN x, s",
                "1, 10; 2, 11",
            ),
            // Writes: once per row, read after the whole statement before.
            (
                "FOR i IN [1, 2, 3] CALL { INSERT (:Lg) } RETURN i ;; MATCH (l:Lg) RETURN COUNT(*) AS k",
                "3",
            ),
            (
                "FOR i IN [3, 1, 2] CALL (i) { INSERT (:Lg {i: i}) } FINISH ;; \
                 MATCH (l:Lg) RETURN l.i AS i",
                "1; 2; 3",
            ),
            (
                "MATCH (p:P) CALL { INSERT (:P {x: 100}) } RETURN COUNT(*) AS k",
                "4",
            ),
            (
                "MATCH (p:P) CALL { INSERT (:P {x: 100}) } FINISH ;; MATCH (p:P) RETURN COUNT(*) AS k",
                "8",
            ),
            (
                "MATCH (p:P) CALL (p) { SET p.x = p.x * 2 } RETURN p.x AS x",
                "2; 4; 6; 8",
            ),
            (
                "MATCH (p:P) WHERE p.x > 2 CALL (p) { DETACH DELETE p } FINISH ;; \
                 MATCH (p:P) RETURN p.x AS x",
                "1; 2",
            ),
            (
                "FOR i IN [] CALL { INSERT (:Lg) } FINISH ;; MATCH (l:Lg) RETURN COUNT(*) AS k",
                "0",
            ),
            (
                "FOR i IN [1, 2, 3] CALL (i) { FILTER i > 1 INSERT (l:Lg {i: i}) RETURN l.i AS j } RETURN i, j",
                "2, 2; 3, 3",
            ),
        ],
    );
}

/// rmp #553 and #544: `YIELD`, blocks of `MATCH` statements, `NO BINDINGS`
/// and `TEMP`.
#[test]
fn matches_that_nest_and_hide() {
    let (_d, e) = db();
    rows(&e, PEOPLE);
    check(
        &e,
        &[
            (
                "MATCH (a:P)-[e:KNOWS]->(b) YIELD a RETURN a.x AS x",
                "1; 1; 2",
            ),
            ("MATCH (a:P)-[e:KNOWS]->(b) YIELD a, e RETURN b", "42002"),
            ("MATCH (a:P)-[e:KNOWS]->(b) YIELD z RETURN 1 AS x", "42002"),
            (
                "MATCH (a:P) MATCH (a)-[e:KNOWS]->(b) YIELD b RETURN a.x AS a, b.x AS b",
                "1, 2; 1, 3; 2, 3",
            ),
            (
                "MATCH (a:P) OPTIONAL MATCH (a)-[e:KNOWS]->(b) YIELD b RETURN a.x AS a, b.x AS b",
                "1, 2; 1, 3; 2, 3; 3, NULL; 4, NULL",
            ),
            (
                "MATCH (a:P)-[e:KNOWS]->(b) YIELD NO BINDINGS RETURN COUNT(*) AS k",
                "3",
            ),
            (
                "MATCH (a:P)-[e:KNOWS]->(b) YIELD NO BINDINGS RETURN a",
                "42002",
            ),
            ("MATCH (a:P) RETURN NO BINDINGS", "(); (); (); ()"),
            ("MATCH (TEMP a:P)-[:KNOWS]->(b) RETURN b.x AS x", "2; 3; 3"),
            ("MATCH (TEMP a:P)-[:KNOWS]->(b) RETURN a", "42002"),
            ("MATCH (temp:P) RETURN temp.x AS x", "1; 2; 3; 4"),
            // The columns are `b` and `e` alone.
            (
                "MATCH (TEMP a:P)-[e:KNOWS]->(b) RETURN * NEXT RETURN b.x AS x, e.w AS w",
                "2, 1; 3, 2; 3, 3",
            ),
            (
                "MATCH (TEMP a:P)-[e:KNOWS]->(b) RETURN * NEXT RETURN a",
                "42002",
            ),
            // One column, and one row per edge.
            (
                "MATCH (a:P)-[e:KNOWS]->(b) YIELD a RETURN * NEXT RETURN a.x AS x",
                "1; 1; 2",
            ),
            (
                "MATCH (a:P)-[e:KNOWS]->(b) YIELD a RETURN * NEXT RETURN b",
                "42002",
            ),
            (
                "MATCH (TEMP temp:P)-[e:KNOWS]->(b) RETURN e.w AS w",
                "1; 2; 3",
            ),
            (
                "MATCH (p:P) OPTIONAL { MATCH (p)-[:KNOWS]->(f) MATCH (f)-[:LIVES]->(c) } \
                 RETURN p.x AS p, f.x AS f, c.name AS c",
                "1, 3, 't'; 2, 3, 't'; 3, NULL, NULL; 4, NULL, NULL",
            ),
            (
                "MATCH (p:P) OPTIONAL ( MATCH (p)-[:KNOWS]->(f) MATCH (f)-[:LIVES]->(c) ) \
                 RETURN p.x AS p, f.x AS f",
                "1, 3; 2, 3; 3, NULL; 4, NULL",
            ),
            (
                "MATCH (p:P) OPTIONAL { MATCH (p)-[:KNOWS]->(f) OPTIONAL { MATCH (f)-[:LIVES]->(c) } } \
                 RETURN p.x AS p, f.x AS f, c.name AS c",
                "1, 2, NULL; 1, 3, 't'; 2, 3, 't'; 3, NULL, NULL; 4, NULL, NULL",
            ),
            (
                "MATCH (p:P) WHERE EXISTS { MATCH (p)-[:KNOWS]->(f) MATCH (f)-[:LIVES]->(c) } RETURN p.x AS x",
                "1; 2",
            ),
            (
                "MATCH (p:P) WHERE EXISTS { MATCH (p)-[:KNOWS]->(f), (f)-[:LIVES]->(c) } RETURN p.x AS x",
                "1; 2",
            ),
            (
                "MATCH (p:P) WHERE EXISTS { OPTIONAL MATCH (p)-[:KNOWS]->(f) MATCH (p) } RETURN p.x AS x",
                "1; 2; 3; 4",
            ),
        ],
    );
}

/// rmp #569: an aggregate over a group variable folds each row's list, and
/// an expression over one gives the list of its values.
#[test]
fn group_variables() {
    let (_d, e) = db();
    rows(&e, CHAIN);
    let two = "MATCH (a:Step) ((x:Step)-[e:LINK]->(y:Step)){2} (b:Step) WHERE a.step = 0";
    let up = "MATCH (a:Step {step: 0}) ((x)-[e:LINK]->(y)){0,3} (b:Step)";
    let of = |m: &str, r: &str| format!("{m} {r}");
    check(
        &e,
        &[
            (&of(two, "RETURN SUM(y.step) AS t"), "3"),
            (&of(two, "RETURN y.step AS s"), "[1, 2]"),
            (&of(two, "RETURN y.step + 1 AS s"), "[2, 3]"),
            (&of(two, "RETURN y.step - x.step AS s"), "[1, 1]"),
            (&of(two, "RETURN SUM(y.step * b.step) AS t"), "6"),
            (
                &of(
                    two,
                    "RETURN COLLECT_LIST(e.k) AS l, AVG(e.k) AS a, MIN(e.k) AS i, MAX(e.k) AS m",
                ),
                "[1, 2], 1.5, 1, 2",
            ),
            (
                &of(
                    two,
                    "RETURN PERCENTILE_DISC(e.k, 0.5) AS l, PERCENTILE_CONT(e.k, 0.5) AS c",
                ),
                "1, 1.5",
            ),
            (&of(two, "RETURN COUNT(DISTINCT e.k / e.k) AS c"), "1"),
            (&of(two, "RETURN y = 1 AS s"), "22G13"),
            (
                &of(up, "RETURN COUNT(e) AS c, SUM(e.k) AS s, e.k AS l"),
                "0, NULL, []; 1, 1, [1]; 2, 3, [1, 2]; 3, 6, [1, 2, 3]",
            ),
            (&of(up, "WHERE COUNT(e) = 2 RETURN b.step AS s"), "2"),
            (&of(up, "LET n = SUM(e.k) FILTER n > 1 RETURN n"), "3; 6"),
            (
                &of(up, "RETURN SUM(e.k) AS s ORDER BY COUNT(e) DESC"),
                "> 6; 3; 1; NULL",
            ),
            // Beside an aggregate of the rows.
            (&of(up, "RETURN SUM(SUM(e.k)) AS s"), "10"),
            (
                &of(up, "LET n = COUNT(e) RETURN n, COUNT(*) AS k GROUP BY n"),
                "0, 1; 1, 1; 2, 1; 3, 1",
            ),
            (
                "MATCH (a:Step {step: 0})-[e:LINK]->{1}(b)-[f:LINK]->{1}(c) RETURN SUM(e.k + f.k) AS s",
                "42000",
            ),
        ],
    );
}

/// rmp #584 and #568: definitions are evaluated in order, once for a body;
/// `LET … IN … END` is evaluated when its value is needed.
#[test]
fn definitions_and_let_expressions() {
    let (_d, e) = db();
    rows(&e, PEOPLE);
    let mut params = Params::new();
    params.insert("n".into(), ints(0..3_000));
    check_with(
        &e,
        &params,
        &[
            ("VALUE x = 2 VALUE y = x * 3 RETURN y", "6"),
            ("VALUE y = x VALUE x = 1 RETURN y", "42002"),
            ("VALUE x = 1 VALUE x = 2 RETURN x", "42000"),
            ("VALUE x = 1 RETURN *", "42000"),
            ("VALUE x = 1 RETURN 2 AS a NEXT RETURN a + x AS b", "3"),
            (
                "VALUE v = VALUE { MATCH (p:P) RETURN MAX(p.x) AS m } MATCH (p:P) WHERE p.x = v RETURN p.name AS n",
                "'d'",
            ),
            (
                "TABLE t = { MATCH (p:P) RETURN p.x AS x } FOR r IN TABLE t RETURN SUM(r.x) AS s",
                "10",
            ),
            (
                "TABLE t = { MATCH (p:P) RETURN p.x AS x } FOR r IN t FOR s IN t RETURN COUNT(*) AS k",
                "16",
            ),
            (
                "GRAPH g = CURRENT_GRAPH USE g MATCH (p:P) RETURN COUNT(*) AS k",
                "4",
            ),
            ("VALUE x :: INT8 = 5 RETURN x", "5"),
            ("VALUE x :: INT8 = 300 RETURN x", "22G03"),
            ("VALUE x :: INT8 = 'a' RETURN x", "22G03"),
            ("VALUE x :: INT NOT NULL = NULL RETURN x", "22004"),
            (
                "TABLE t :: TABLE {x INT} = { RETURN 'a' AS x } FOR r IN t RETURN r.x AS x",
                "22G03",
            ),
            (
                "FOR i IN [1, 2] CALL { VALUE x = i * 10 RETURN x + i AS y } RETURN y",
                "11; 22",
            ),
            // A body after NEXT runs once, with no, one and many rows; `x`
            // groups the rows, of which none gives no group.
            (
                "FOR i IN [1, 2, 3] RETURN i NEXT { VALUE x = i RETURN x }",
                "42002",
            ),
            (
                "FOR i IN [] RETURN i NEXT { VALUE x = 7 RETURN COUNT(*) AS k, x }",
                "",
            ),
            (
                "RETURN 1 AS i NEXT { VALUE x = 7 RETURN COUNT(*) AS k, x }",
                "1, 7",
            ),
            (
                "FOR i IN $n RETURN i NEXT { VALUE x = 7 RETURN COUNT(*) AS k, x }",
                "3000, 7",
            ),
            (
                "FOR i IN $n RETURN i NEXT { VALUE x = 7 RETURN i + x AS y } NEXT RETURN SUM(y) AS s",
                "4519500",
            ),
            (
                "FOR i IN [1, 2] RETURN i NEXT { VALUE x = 5 RETURN i + x AS y } UNION ALL { VALUE x = 9 RETURN i + x AS y }",
                "10; 11; 6; 7",
            ),
            // LET … IN … END.
            ("RETURN LET a = 2, b = 3 IN a * b END AS v", "6"),
            (
                "FOR x IN [1, 2] RETURN LET a = x * 2 IN a + a END AS v",
                "4; 8",
            ),
            (
                "RETURN CASE WHEN FALSE THEN LET a = 1 / 0 IN a END ELSE 7 END AS v",
                "7",
            ),
            (
                "RETURN CASE WHEN TRUE THEN LET a = 1 / 0 IN a END ELSE 7 END AS v",
                "22012",
            ),
            (
                "RETURN FALSE AND (LET a = 1 / 0 IN a = 1 END) AS v",
                "FALSE",
            ),
            ("LET a = 1 RETURN LET a = 2 IN a END AS v", "42000"),
            (
                "RETURN LET a = 2 IN VALUE { FOR y IN [a, 5] RETURN SUM(y) AS s } END AS v",
                "7",
            ),
            (
                "MATCH (p:P WHERE LET a = p.x IN a * a > 5 END) RETURN p.x AS x",
                "3; 4",
            ),
            ("LET VALUE x :: INT8 = 5 RETURN x", "5"),
            ("LET VALUE x TYPED INT8 = 300 RETURN x", "22G03"),
            ("LET VALUE x :: INT8 = 'a' RETURN x", "22G03"),
        ],
    );
}

/// rmp #546 and #589: predicates over elements, `XOR`, and the order of
/// paths.
#[test]
fn element_predicates_and_paths() {
    let (_d, e) = db();
    rows(&e, PEOPLE);
    rows(&e, "INSERT (s:S)-[:LOOP]->(s), (u)");
    rows(&e, CHAIN);
    check(
        &e,
        &[
            (
                "RETURN TRUE XOR FALSE AS a, TRUE XOR TRUE AS b, TRUE XOR UNKNOWN AS c, NULL XOR NULL AS d",
                "TRUE, FALSE, NULL, NULL",
            ),
            ("MATCH (n:%) RETURN COUNT(*) AS k", "12"),
            ("MATCH (n:!%) RETURN COUNT(*) AS k", "1"),
            (
                "MATCH (a:P)-[e:KNOWS]->(b) RETURN DISTINCT a IS SOURCE OF e AS s, b IS SOURCE OF e AS t, a IS DESTINATION OF e AS u, b IS NOT DESTINATION OF e AS v",
                "TRUE, FALSE, FALSE, FALSE",
            ),
            (
                "MATCH (a:S)-[e]->(b) RETURN a IS SOURCE OF e AS s, b IS SOURCE OF e AS t, a IS DESTINATION OF e AS u",
                "TRUE, TRUE, TRUE",
            ),
            (
                "MATCH (a:P {x: 4}) OPTIONAL MATCH (a)-[e:KNOWS]->(b) RETURN a IS SOURCE OF e AS s, b IS LABELED P AS l, ELEMENT_ID(b) AS i, PROPERTY_EXISTS(b, x) AS p, SAME(a, b) AS m, ALL_DIFFERENT(a, b) AS d",
                "NULL, NULL, NULL, NULL, NULL, NULL",
            ),
            (
                "MATCH (a:P {x: 1}), (b:P {x: 2}) RETURN SAME(a, a) AS a, SAME(a, b) AS b, ALL_DIFFERENT(a, b) AS c, ALL_DIFFERENT(a, b, a) AS d",
                "TRUE, FALSE, TRUE, FALSE",
            ),
            (
                "MATCH (a:P {x: 4}) RETURN PROPERTY_EXISTS(a, x) AS x, PROPERTY_EXISTS(a, city) AS c, a IS LABELED P AS l, a IS NOT LABELED P AS n, a IS LABELED % AS w",
                "TRUE, FALSE, TRUE, FALSE, TRUE",
            ),
            (
                "MATCH (a:P {x: 1}), (b:P {x: 1}) RETURN ELEMENT_ID(a) = ELEMENT_ID(b) AS s",
                "TRUE",
            ),
            (
                "MATCH (a:P {x: 4}) DELETE a RETURN a IS LABELED P AS l",
                "22G11",
            ),
            ("LET x = 1 RETURN SAME(x, x) AS s", "22G03"),
            // GA09: element by element, a proper prefix first.
            (
                "MATCH p = (a:P)-[:KNOWS]->(b) RETURN DISTINCT p = p AS e, p < p AS l, p <= p AS q",
                "TRUE, FALSE, TRUE",
            ),
            (
                "MATCH p = (a:Step {step: 0})-[:LINK]->{1}(b) MATCH q = (a)-[:LINK]->{2}(c) RETURN p < q AS l, q < p AS g, p = q AS e, q >= p AS h",
                "TRUE, FALSE, FALSE, TRUE",
            ),
            // The order of paths and ORDER BY agree.
            (
                "MATCH p = (a:Step)-[:LINK]->{0,3}(b) MATCH q = (c:Step)-[:LINK]->{0,3}(d) \
                 RETURN COUNT(*) AS n, SUM(CASE WHEN p < q THEN 1 ELSE 0 END) AS l, \
                 SUM(CASE WHEN p = q THEN 1 ELSE 0 END) AS e, SUM(CASE WHEN q < p THEN 1 ELSE 0 END) AS g",
                "324, 153, 18, 153",
            ),
            (
                "MATCH p = (a:Step)-[:LINK]->{0,3}(b) RETURN p ORDER BY p NEXT RETURN COLLECT_LIST(p) AS l \
                 NEXT FOR p IN l WITH OFFSET i FOR q IN l WITH OFFSET j \
                 RETURN SUM(CASE WHEN (p < q) = (i < j) THEN 0 ELSE 1 END) AS wrong",
                "0",
            ),
            // #496.
            (
                "MATCH p = (a:Step {step: 0})-[:LINK]->{0,2}(b) RETURN CARDINALITY(p) AS k",
                "1; 3; 5",
            ),
            (
                "MATCH p = (a:Step {step: 0})-[:LINK]->(b) RETURN SIZE(p) AS k",
                "22G03",
            ),
            (
                "MATCH (a:Step {step: 5}) OPTIONAL MATCH p = (a)-[:LINK]->(b) RETURN CARDINALITY(p) AS k",
                "NULL",
            ),
            (
                "RETURN CARDINALITY({a: 1, b: 2}) AS r, CARDINALITY([1, 2, 3]) AS l",
                "2, 3",
            ),
        ],
    );
}

/// rmp #548: the position of a list's elements restarts for each row, goes
/// on over batches, and counts elements that are null.
#[test]
fn positions_of_list_elements() {
    let (_d, e) = db();
    let mut params = Params::new();
    params.insert("n".into(), ints(0..3_000));
    check_with(
        &e,
        &params,
        &[
            (
                "FOR x IN ['a', 'b'] WITH ORDINALITY i RETURN x, i",
                "'a', 1; 'b', 2",
            ),
            (
                "FOR x IN ['a', NULL] WITH OFFSET i RETURN x, i",
                "'a', 0; NULL, 1",
            ),
            ("FOR x IN [] WITH OFFSET i RETURN x, i", ""),
            ("FOR x IN NULL WITH OFFSET i RETURN x, i", ""),
            (
                "FOR l IN [[7, 8], [], [9]] FOR x IN l WITH ORDINALITY i RETURN x, i",
                "7, 1; 8, 2; 9, 1",
            ),
            (
                "FOR k IN [0, 1] FOR x IN $n WITH OFFSET i RETURN k, COUNT(*) AS c, \
                 SUM(CASE WHEN x = i THEN 0 ELSE 1 END) AS wrong GROUP BY k",
                "0, 3000, 0; 1, 3000, 0",
            ),
            (
                "FOR x IN $n WITH ORDINALITY i FILTER i > 2999 RETURN x, i",
                "2999, 3000",
            ),
            ("FOR x IN [1] WITH OFFSET x RETURN x", "42000"),
        ],
    );
}

/// rmp #546 and #555: the forms of `CASE` that test an element or a type,
/// labels of a value of any type, and type tests, which are never null.
#[test]
fn tests_of_elements_and_types() {
    let (_d, e) = db();
    rows(&e, PEOPLE);
    check(
        &e,
        &[
            (
                "MATCH (n) LET c = CASE n WHEN IS LABELED P THEN 1 WHEN IS NOT LABELED P THEN 2 END \
                 RETURN c, COUNT(*) AS k GROUP BY c",
                "1, 4; 2, 1",
            ),
            (
                "MATCH (a:P {x: 1})-[e:KNOWS]->(b) RETURN CASE a WHEN IS DESTINATION OF e THEN 'd' \
                 WHEN IS SOURCE OF e THEN 's' END AS a, CASE b WHEN IS SOURCE OF e THEN 's' \
                 WHEN IS DESTINATION OF e THEN 'd' END AS b",
                "'s', 'd'; 's', 'd'",
            ),
            (
                "MATCH (a:P {x: 1})-[e:KNOWS {w: 1}]->(b) FOR v IN [a, e, NULL] \
                 RETURN v IS LABELED P AS p, v IS LABELED KNOWS AS k",
                "FALSE, TRUE; NULL, NULL; TRUE, FALSE",
            ),
            ("FOR v IN [1] RETURN v IS LABELED P AS p", "22G03"),
            ("RETURN 1 IS LABELED P AS p", "42001"),
            (
                "RETURN 1 IS TYPED INT AS a, NULL IS TYPED INT AS b, 'a' IS NOT TYPED INT AS c, \
                 NULL IS TYPED NULL AS d, NULL IS TYPED INT NOT NULL AS e, 1 IS TYPED NOTHING AS f, \
                 NULL IS TYPED NOTHING AS g, NULL IS TYPED ANY AS h",
                "TRUE, TRUE, TRUE, TRUE, FALSE, FALSE, FALSE, TRUE",
            ),
            (
                "FOR v IN [1, 'a', 2.5, NULL] RETURN CASE v WHEN IS TYPED INT NOT NULL THEN 'i' \
                 WHEN IS TYPED STRING NOT NULL THEN 's' WHEN IS NOT TYPED NULL THEN 'o' ELSE 'n' END AS t",
                "'i'; 'n'; 'o'; 's'",
            ),
            (
                "MATCH (n) RETURN n IS TYPED (:P) AS p, n IS TYPED (:P {city STRING NOT NULL}) AS c, \
                 n IS TYPED NODE AS n, n IS TYPED EDGE AS e",
                "FALSE, FALSE, TRUE, FALSE; TRUE, FALSE, TRUE, FALSE; TRUE, TRUE, TRUE, FALSE; \
                 TRUE, TRUE, TRUE, FALSE; TRUE, TRUE, TRUE, FALSE",
            ),
            (
                "MATCH (:P {x: 1})-[e:KNOWS {w: 1}]->() RETURN e IS TYPED (:P)-[:KNOWS]->(:P) AS a, \
                 e IS TYPED (:P)-[:KNOWS]->(:T) AS b, e IS TYPED (:P)-[:LIVES]->(:P) AS c, \
                 e IS TYPED (:P)-[:KNOWS {w STRING}]->(:P) AS d, e IS TYPED EDGE AS e",
                "TRUE, FALSE, FALSE, FALSE, TRUE",
            ),
        ],
    );
}

/// rmp #555: `NOT NULL` in a closed graph makes a property mandatory.
#[test]
fn a_closed_graph_requires_its_properties() {
    let (_d, e) = db();
    rows(&e, "CREATE GRAPH g { (:P {x INT NOT NULL, y INT}) }");
    check(
        &e,
        &[
            ("USE g INSERT (:P)", "G2000"),
            ("USE g INSERT (:P {y: 1})", "G2000"),
            ("USE g INSERT (:P {x: 'a'})", "G2000"),
            (
                "USE g INSERT (:P {x: 1}) ;; USE g MATCH (p:P) RETURN p.x AS x",
                "1",
            ),
            (
                "USE g INSERT (:P {x: 1}) ;; USE g MATCH (p:P) SET p.x = NULL",
                "G2000",
            ),
            (
                "USE g INSERT (:P {x: 1}) ;; USE g MATCH (p:P) REMOVE p.x",
                "G2000",
            ),
            (
                "USE g INSERT (:P {x: 1}) ;; USE g MATCH (p:P) REMOVE p.x SET p.x = 2 RETURN p.x AS x",
                "G2000",
            ),
        ],
    );
}

/// rmp #529: what lpg does on points that Cor 1 of the standard changes. The
/// table of OQ-005 names the reference projects that do the same, or differ.
#[test]
fn the_points_of_corrigendum_1() {
    let (_d, e) = db();
    rows(
        &e,
        "INSERT (:P {name: 'a', x: 1}), (:P {name: 'b', x: 2}), (:Q {name: 'c'})",
    );
    // GG26: the same property has two types.
    rows(
        &e,
        "CREATE GRAPH g { (:P {x INT}), (:Q {x STRING}), (:P)-[:R]->(:Q) }",
    );
    check(
        &e,
        &[
            // 21.3: TYPE is not reserved.
            ("LET type = 1 RETURN type", "1"),
            ("MATCH (TYPE:Q) RETURN TYPE.name AS type", "'c'"),
            // 18.9: a closed dynamic union may have one member.
            (
                "RETURN 1 IS TYPED ANY<INT> AS a, 'x' IS TYPED ANY VALUE<INT> AS b, CAST('3' AS ANY<INT>) AS c",
                "TRUE, FALSE, 3",
            ),
            // 14.10: a sort key may hold an aggregate that no item has.
            (
                "FOR x IN [1, 2, 2] RETURN x ORDER BY COUNT(*) DESC",
                "> 2; 1",
            ),
            // 14.11 and 14.12: a grouping key holds no aggregate.
            ("MATCH (p:P) RETURN COUNT(*) AS k GROUP BY k", "42000"),
            (
                "SELECT COUNT(*) AS k FROM CURRENT_GRAPH MATCH (p:P) GROUP BY k",
                "42000",
            ),
            // 15.1: a body without a result keeps each row, and a column may
            // not have the name of a variable, imported or not.
            (
                "FOR x IN [1, 2] CALL { MATCH (p:P) FINISH } RETURN x",
                "1; 2",
            ),
            ("LET x = 1 CALL { RETURN 2 AS x } RETURN x", "42000"),
            ("LET x = 1 CALL () { RETURN 2 AS x } RETURN x", "42000"),
            // 16.8 and 18.1: a label that a closed graph type has not, or has
            // for the other kind of element, matches nothing.
            (
                "USE g INSERT (:P {x: 1})-[:R]->(:Q {x: 'a'}) ;; USE g MATCH (n:P|Z) RETURN n.x AS x",
                "1",
            ),
            (
                "USE g INSERT (:P {x: 1})-[:R]->(:Q {x: 'a'}) ;; USE g MATCH (n:R) RETURN n.x AS x",
                "",
            ),
            (
                "USE g INSERT (:P {x: 1})-[:R]->(:Q {x: 'a'}) ;; USE g MATCH ()-[r:P]->() RETURN 1 AS x",
                "",
            ),
            // 20.7: an element is the operand of a simple CASE, beside values
            // and parts of predicates.
            (
                "MATCH (p:P) RETURN p.name AS n, CASE p WHEN IS LABELED Q THEN 1 WHEN p THEN 2 ELSE 3 END AS c",
                "'a', 2; 'b', 2",
            ),
            // 22.17, with GG26: each element type keeps its own type.
            (
                "USE g INSERT (:P {x: 1}), (:Q {x: 'a'}) ;; USE g MATCH (n) RETURN n.x AS x",
                "'a'; 1",
            ),
            ("USE g INSERT (:P {x: 'a'})", "G2000"),
        ],
    );
}
