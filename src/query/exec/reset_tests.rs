//! Tests of set operators whose operands are reset after their last row
//! (rmp #656) and run again: the expected rows are computed here, from the
//! rows of each operand run without a set operator.

use super::charge::Ledger;
use super::ops::spy;
use super::tests::support::{rows, session};
use super::{BATCH, Params, collect, run};
use crate::storage::engine::Engine;
use crate::tx::Isolation;
use crate::tx::tests::db_with_cap;
use crate::types::Value;

/// Operands over the variable `x`, which end in every way: at the end of their
/// input, at a `LIMIT`, below a blocking operator, without a row.
const OPERANDS: &[&str] = &[
    "MATCH ANY (a)-[]->{1,3}(b) WHERE a.i = x RETURN b.i AS v",
    "MATCH SHORTEST 1 GROUPS (a)-[e]-{1,2}(b) WHERE a.i = x RETURN b.i AS v LIMIT 1",
    "MATCH TRAIL (a)-[]->{1,3}(b) WHERE a.i = x RETURN b.i AS v ORDER BY v DESC LIMIT 2",
    "MATCH ANY (a)-[]->{1,3}(b) WHERE a.i = x RETURN COUNT(b.i) AS v",
    "MATCH (a)-[]->{1,2}(b) WHERE a.i < x RETURN DISTINCT b.i AS v",
    "OPTIONAL MATCH ALL SHORTEST (a)-[]->{1,2}(b) WHERE a.i = x RETURN b.i AS v",
    "FOR y IN [1, 1, 2] RETURN y AS v",
];

/// The rows of `text`, in batches of at most `batch` rows.
fn run_in(e: &Engine, text: &str, batch: usize) -> Vec<Vec<Value>> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut c = run(text, &mut tx, &session(), &Params::new())
        .unwrap_or_else(|err| panic!("{text}: {err}"));
    let width = c.st.width;
    c.st.ledger = Ledger::sized(
        (4 * batch * width.max(1) * size_of::<Value>()) as u64,
        1,
        width,
    );
    collect(&mut c, &mut tx).unwrap_or_else(|err| panic!("{text}: {err}"))
}

/// The rows of `l` that `op` returns against those of the operands `rs`.
fn combined(op: &str, l: &[Value], rs: &[Vec<Value>]) -> Vec<Value> {
    let distinct = |v: Vec<Value>| {
        let mut out: Vec<Value> = Vec::new();
        for x in v {
            if !out.contains(&x) {
                out.push(x);
            }
        }
        out
    };
    let mut all = l.to_vec();
    match op {
        "UNION ALL" | "UNION" => {
            all.extend(rs.iter().flatten().cloned());
            if op == "UNION" { distinct(all) } else { all }
        }
        "OTHERWISE" => {
            let first = std::iter::once(l).chain(rs.iter().map(Vec::as_slice));
            first
                .into_iter()
                .find(|r| !r.is_empty())
                .unwrap_or(&[])
                .to_vec()
        }
        "EXCEPT ALL" => {
            for r in rs.iter().flatten() {
                if let Some(i) = all.iter().position(|v| v == r) {
                    all.remove(i);
                }
            }
            all
        }
        "INTERSECT ALL" => {
            for r in rs {
                let mut left = r.clone();
                all.retain(|v| {
                    let at = left.iter().position(|w| w == v);
                    at.map(|i| left.remove(i)).is_some()
                });
            }
            all
        }
        "EXCEPT" => {
            all.retain(|v| !rs.iter().flatten().any(|r| r == v));
            distinct(all)
        }
        "INTERSECT" => {
            all.retain(|v| rs.iter().all(|r| r.contains(v)));
            distinct(all)
        }
        _ => unreachable!("{op}"),
    }
}

fn sorted(mut r: Vec<Vec<Value>>) -> Vec<String> {
    r.sort_by_key(|r| format!("{r:?}"));
    r.iter().map(|r| format!("{r:?}")).collect()
}

/// Every operator over operands that run once per outer row, in every place of
/// a composite query, in batches of 1, 3 and [`BATCH`] rows, in memory and in
/// the sorted mode.
#[test]
fn an_operand_reset_after_its_last_row_runs_again() {
    let (_d, e) = db_with_cap(64 << 20);
    rows(
        &e,
        "INSERT (a:A {i: 1}), (b:A {i: 2}), (a)-[:R]->(b), (b)-[:R]->(a), (a)-[:R]->(a)",
    );
    let xs = [1i64, 2, 3, 1];
    let alone = |x: i64, operand: &str| -> Vec<Value> {
        run_in(
            &e,
            &format!("FOR x IN [{x}] CALL (x) {{ {operand} }} RETURN v"),
            BATCH,
        )
        .into_iter()
        .map(|mut r| r.remove(0))
        .collect()
    };
    let known: Vec<Vec<Vec<Value>>> = OPERANDS
        .iter()
        .map(|o| (1..=3).map(|x| alone(x, o)).collect())
        .collect();
    let of = |o: usize, x: i64| known[o][x as usize - 1].clone();
    assert!((0..OPERANDS.len()).all(|o| (1..=3).any(|x| !of(o, x).is_empty())));
    let n = OPERANDS.len();
    let mut checked = 0;
    for op in [
        "UNION ALL",
        "UNION",
        "EXCEPT ALL",
        "EXCEPT",
        "INTERSECT ALL",
        "INTERSECT",
        "OTHERWISE",
    ] {
        for (i, a) in OPERANDS.iter().enumerate() {
            for (j, b) in OPERANDS.iter().enumerate() {
                let k = (i + 2 * j + 1) % n;
                let c = OPERANDS[k];
                let flat = format!("{a} {op} {b} {op} {c}");
                let nested = format!("{{ {a} {op} {b} }} UNION ALL {{ {b} {op} {c} }}");
                let shared = format!("LET z = x NEXT {a} {op} {b} {op} {c}")
                    .replace("LET z = x", "RETURN x");
                let flat_of = |x| combined(op, &of(i, x), &[of(j, x), of(k, x)]);
                let nested_of = |x| {
                    let mut l = combined(op, &of(i, x), &[of(j, x)]);
                    l.extend(combined(op, &of(j, x), &[of(k, x)]));
                    l
                };
                let per = |f: &dyn Fn(i64) -> Vec<Value>| -> Vec<Vec<Value>> {
                    xs.iter()
                        .flat_map(|x| f(*x).into_iter().map(|v| vec![Value::Int(*x), v]))
                        .collect()
                };
                let outer = "FOR x IN [1, 2, 3, 1]";
                let cases = [
                    (
                        format!("{outer} CALL (x) {{ {flat} }} RETURN x, v"),
                        per(&flat_of),
                    ),
                    (
                        format!("{outer} CALL (x) {{ {nested} }} RETURN x, v"),
                        per(&nested_of),
                    ),
                    (
                        format!("{outer} CALL (x) {{ {shared} }} RETURN x, v"),
                        per(&flat_of),
                    ),
                    (
                        format!("{outer} OPTIONAL CALL (x) {{ {flat} }} RETURN x, v"),
                        per(&|x| {
                            let r = flat_of(x);
                            if r.is_empty() { vec![Value::Null] } else { r }
                        }),
                    ),
                    (
                        format!("{outer} FILTER EXISTS {{ {flat} }} RETURN x, 0 AS v"),
                        per(&|x| vec![Value::Int(0); usize::from(!flat_of(x).is_empty())]),
                    ),
                    (
                        format!(
                            "{outer} RETURN x, VALUE {{ {flat} NEXT RETURN COUNT(*) AS v }} AS v"
                        ),
                        per(&|x| vec![Value::Int(flat_of(x).len() as i64)]),
                    ),
                    (
                        format!(
                            "{outer} CALL (x) {{ {flat} NEXT RETURN v LIMIT 1 }} RETURN x, 0 AS v"
                        ),
                        per(&|x| vec![Value::Int(0); usize::from(!flat_of(x).is_empty())]),
                    ),
                ];
                for (text, want) in cases {
                    let want = sorted(want);
                    for batch in [1, 3, BATCH] {
                        for spill in [None, Some(2)] {
                            spy::SPILL_AT_ROW.with(|c| c.set(spill));
                            let got = sorted(run_in(&e, &text, batch));
                            spy::SPILL_AT_ROW.with(|c| c.set(None));
                            assert_eq!(got, want, "batch {batch}, spill {spill:?}: {text}");
                            checked += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(checked, 7 * n * n * 7 * 6);
}

/// The input that the operands share, when several of them read it, again for
/// each outer row, and an operand stops before its end.
#[test]
fn the_shared_input_is_read_from_its_start_by_every_operand() {
    let (_d, e) = db_with_cap(64 << 20);
    let input = "FOR y IN [x, 7, 8, 9] RETURN y";
    let inner = "RETURN y AS v LIMIT 1 UNION ALL RETURN y AS v";
    let all = |x: i64| [x, 7, 8, 9];
    for batch in [1, 3, BATCH] {
        for (body, want) in [
            (
                format!("{input} NEXT RETURN y AS v LIMIT 2 UNION ALL RETURN y AS v"),
                (|x, a: [i64; 4]| [&[x, 7][..], &a[..]].concat()) as fn(i64, [i64; 4]) -> Vec<i64>,
            ),
            (
                format!(
                    "{input} NEXT {{ {inner} }} UNION ALL {{ {inner} }} UNION ALL RETURN y AS v"
                ),
                |x, a| [&[x][..], &a[..], &[x][..], &a[..], &a[..]].concat(),
            ),
            (
                format!("{input} NEXT RETURN y AS v EXCEPT ALL RETURN y AS v LIMIT 1"),
                |_, a| a[1..].to_vec(),
            ),
            (
                format!("{input} NEXT RETURN y AS v INTERSECT ALL RETURN y AS v LIMIT 3"),
                |_, a| a[..3].to_vec(),
            ),
            (
                format!("{input} NEXT {{ RETURN y NEXT {inner} }} UNION ALL RETURN y AS v LIMIT 1"),
                |x, a| [&[x][..], &a[..], &[x][..]].concat(),
            ),
        ] {
            let text = format!("FOR x IN [1, 2, 3] CALL (x) {{ {body} }} RETURN x, v");
            let got = run_in(&e, &text, batch);
            let want: Vec<Vec<Value>> = (1..=3)
                .flat_map(|x| {
                    let v = want(x, all(x));
                    v.into_iter()
                        .map(move |v| vec![Value::Int(x), Value::Int(v)])
                })
                .collect();
            assert_eq!(got, want, "batch {batch}: {text}");
        }
    }
}

/// The error of an operand comes after the rows before it, also when an operand
/// before it was reset, and a `LIMIT` that stops before it hides it.
#[test]
fn the_error_of_an_operand_follows_the_rows_before_it() {
    let (_d, e) = db_with_cap(64 << 20);
    let bad = "FOR y IN [1, 2, 0, 3] RETURN 2 / y AS v";
    let good = "FOR y IN [5, 6] RETURN y AS v";
    let q = |op: &str, a: &str, b: &str| format!("{a} {op} {b}");
    let hidden = format!("{bad} LIMIT 2");
    let mut cases = vec![
        (q("UNION ALL", good, bad), vec![5, 6, 2, 1], true),
        (q("UNION ALL", bad, good), vec![2, 1], true),
        (q("UNION ALL", &hidden, good), vec![2, 1, 5, 6], false),
        (q("UNION ALL", &hidden, bad), vec![2, 1, 2, 1], true),
        (q("EXCEPT ALL", bad, good), vec![2, 1], true),
        (q("EXCEPT ALL", good, bad), vec![], true),
        (q("EXCEPT ALL", good, &hidden), vec![5, 6], false),
        (q("INTERSECT ALL", bad, &hidden), vec![2, 1], true),
        (q("INTERSECT ALL", &hidden, bad), vec![], true),
        (q("OTHERWISE", bad, good), vec![2, 1], true),
        (
            q("OTHERWISE", "FOR y IN [] RETURN y AS v", bad),
            vec![2, 1],
            true,
        ),
        (q("OTHERWISE", &hidden, bad), vec![2, 1], false),
    ];
    for (text, want, fails) in cases.clone() {
        // Each outer row runs the operands again, up to the error.
        let twice = if fails {
            want.clone()
        } else {
            [&want[..], &want[..]].concat()
        };
        cases.push((
            format!("FOR x IN [1, 2] CALL (x) {{ {text} }} RETURN v"),
            twice,
            fails,
        ));
    }
    for (text, want, fails) in cases {
        for batch in [1, 3, BATCH] {
            for spill in [None, Some(1), Some(2)] {
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                let mut c = run(&text, &mut tx, &session(), &Params::new()).unwrap();
                let width = c.st.width;
                c.st.ledger =
                    Ledger::sized((4 * batch * width * size_of::<Value>()) as u64, 1, width);
                spy::SPILL_AT_ROW.with(|c| c.set(spill));
                let mut got = Vec::new();
                let code = loop {
                    match c.next_batch(&mut tx) {
                        Ok(Some(b)) => got.extend(b.rows().map(|r| r[0].clone())),
                        Ok(None) => break None,
                        Err(e) => break Some(e.code().to_string()),
                    }
                };
                spy::SPILL_AT_ROW.with(|c| c.set(None));
                let want: Vec<Value> = want.iter().map(|v| Value::Int(*v)).collect();
                assert_eq!(
                    (got, code.as_deref()),
                    (want, fails.then_some("22012")),
                    "batch {batch}, spill {spill:?}: {text}"
                );
            }
        }
    }
}

/// A definition has its value for the whole run of its body and in the bodies
/// inside it, however often they run and wherever a `LIMIT` stops them, and
/// the definitions of a body that ended are gone, not those of the others
/// (rmp #661).
#[test]
fn a_definition_is_in_force_while_its_body_runs() {
    let (_d, e) = db_with_cap(256 << 20);
    let cases: &[(&str, &str, &[&[i64]])] = &[
        (
            "a definition of the statement, read after each body and by a later part",
            "VALUE g = 100 FOR x IN [1, 2, 1] CALL (x) { VALUE v = x * 10 RETURN v + g AS u } \
             RETURN x, u, g + u AS w NEXT RETURN x, u, w, g",
            &[
                &[1, 110, 210, 100],
                &[2, 120, 220, 100],
                &[1, 110, 210, 100],
            ],
        ),
        (
            "an outer definition, read after an inner body ended",
            "FOR x IN [1, 2, 1] CALL (x) { VALUE v = x * 10 CALL (x) { VALUE w = v + x \
             FOR y IN [1, 2] RETURN w + y AS a } RETURN a, a + v AS b } RETURN x, a, b",
            &[
                &[1, 12, 22],
                &[1, 13, 23],
                &[2, 23, 43],
                &[2, 24, 44],
                &[1, 12, 22],
                &[1, 13, 23],
            ],
        ),
        (
            "a limit between a definition and its last reader",
            "FOR x IN [1, 2, 1] CALL (x) { VALUE v = x * 10 FOR y IN [1, 2, 3] RETURN y LIMIT 1 \
             NEXT RETURN y + v AS u } RETURN x, u",
            &[&[1, 11], &[2, 21], &[1, 11]],
        ),
        (
            "a limit above bodies, with a definition read above it",
            "VALUE g = 100 FOR x IN [1, 2, 3] CALL (x) { VALUE v = x * 10 FOR y IN [1, 2] \
             RETURN v + y AS u } RETURN u LIMIT 3 NEXT RETURN u, u + g AS w",
            &[&[11, 111], &[12, 112], &[21, 121]],
        ),
        (
            "a limit of 0, whose definitions the part above reads",
            "FOR x IN [1, 2] CALL (x) { VALUE v = x * 10 FOR y IN [1, 2] RETURN y LIMIT 0 \
             NEXT RETURN COUNT(*) + v AS u } RETURN x, u",
            &[&[1, 10], &[2, 20]],
        ),
        (
            "operands with a definition of the same name",
            "VALUE g = 100 FOR x IN [1, 2] CALL (x) { { VALUE v = x + g RETURN v AS u } UNION ALL \
             { VALUE v = x * 2 RETURN v AS u } UNION ALL { RETURN g AS u } } RETURN x, u",
            &[&[1, 101], &[1, 2], &[1, 100], &[2, 102], &[2, 4], &[2, 100]],
        ),
        (
            "subqueries",
            "VALUE g = 100 FOR x IN [1, 2, 3] \
             FILTER EXISTS { VALUE v = x FOR y IN [1, 3, 3] FILTER y = v RETURN y } \
             RETURN x, VALUE { VALUE v = x * 10 RETURN v + g } AS u, g AS w",
            &[&[1, 110, 100], &[3, 130, 100]],
        ),
        (
            "a sort and a sum between a definition and its last reader",
            "FOR x IN [1, 2] CALL (x) { VALUE v = x * 10 FOR y IN [2, 1] RETURN y ORDER BY y NEXT \
             RETURN SUM(y) AS s NEXT RETURN s + v AS u } RETURN x, u",
            &[&[1, 13], &[2, 23]],
        ),
    ];
    for (name, text, want) in cases {
        let want: Vec<Vec<Value>> = want
            .iter()
            .map(|r| r.iter().map(|v| Value::Int(*v)).collect())
            .collect();
        for batch in [1, 3, BATCH] {
            assert_eq!(run_in(&e, text, batch), want, "{name}, batch {batch}");
        }
    }
    // A body that fails: the rows before it, then its error.
    for (text, want) in [
        (
            "VALUE g = 100 FOR x IN [1, 2, 0, 3] CALL (x) { VALUE v = 10 / x RETURN v + g AS u } \
             RETURN u",
            &[110, 105][..],
        ),
        (
            "FOR x IN [1, 2, 0, 3] CALL (x) { VALUE v = x * 10 CALL (x) { VALUE w = 10 / x \
             RETURN w + v AS u } RETURN u } RETURN u",
            &[20, 25],
        ),
    ] {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let mut c = run(text, &mut tx, &session(), &Params::new()).unwrap();
        let mut got = Vec::new();
        let code = loop {
            match c.next_batch(&mut tx) {
                Ok(Some(b)) => got.extend(b.rows().map(|r| r[0].clone())),
                Ok(None) => break None,
                Err(e) => break Some(e.code().to_string()),
            }
        };
        let want: Vec<Value> = want.iter().map(|v| Value::Int(*v)).collect();
        assert_eq!((got, code.as_deref()), (want, Some("22012")), "{text}");
    }
}
