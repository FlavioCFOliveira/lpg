//! Durations in GQL against the results of Neo4j 2026.09.0 (rmp #451).

use super::Params;
use std::path::Path;

use super::tests::support::rows_in;
use crate::storage::engine::Engine;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::{Value, temporal};

/// The rows of `text`, or the error's GQLSTATUS.
fn ask(e: &Engine, text: &str) -> Result<Vec<Value>, String> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    rows_in(&mut tx, text, &Params::new())
        .map(|r| r.into_iter().map(|mut row| row.remove(0)).collect())
        .map_err(|err| err.code().to_owned())
}

/// `v` as Neo4j's `toString` writes it, but for the two differences of a
/// temporal text that [`neo4j_text`] removes.
fn text(v: &Value) -> String {
    match v {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        _ => temporal::format(v).unwrap_or_else(|| panic!("{v:?}")),
    }
}

/// Neo4j's text of a value in lpg's lexical form: offset `Z` is `+00:00`,
/// and a year before 0 has six digits.
fn neo4j_text(want: &str) -> String {
    let want = match want.strip_suffix('Z') {
        Some(w) if w.contains(':') => format!("{w}+00:00"),
        _ => want.to_owned(),
    };
    match want.strip_prefix('-') {
        Some(w) if w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('-') => {
            format!("-00{w}")
        }
        _ => want,
    }
}

/// `x` with an exponent for each number that has a fraction: a GQL literal
/// without one is a decimal, which lpg does not support (GL05).
fn float_literals(x: &str) -> String {
    let literals = |part: &str| {
        let mut out = String::new();
        let numbers = |c: char| c.is_ascii_digit() || c == '.' || c == 'e';
        for word in part.split_inclusive(|c| !numbers(c)) {
            let n = word.trim_end_matches(|c| !numbers(c));
            let fraction = n.starts_with(|c: char| c.is_ascii_digit()) && n.contains('.');
            out.push_str(n);
            if fraction && !n.contains('e') {
                out.push_str("e0");
            }
            out.push_str(&word[n.len()..]);
        }
        out
    };
    // Every second part is between quotes, and stays as it is.
    let parts: Vec<String> = x
        .split('\'')
        .enumerate()
        .map(|(i, p)| {
            if i % 2 == 0 {
                literals(p)
            } else {
                p.to_owned()
            }
        })
        .collect();
    parts.join("'")
}

/// The GQL statement for the Cypher expression `x`.
fn gql(x: &str) -> String {
    if let Some((list, rest)) = x.strip_prefix("UNWIND [").and_then(|x| x.split_once(']')) {
        let list: Vec<String> = list.split(',').map(|d| format!("DURATION {d}")).collect();
        let list = format!("FOR d IN [{}]", list.join(", "));
        let call = ["min", "max", "sum", "avg"]
            .iter()
            .find(|f| rest.contains(&format!("{f}(")));
        return match call {
            Some(f) => format!("{list} RETURN {f}(d) AS x"),
            None if rest.contains("DESC") => format!("{list} RETURN d AS x ORDER BY x DESC"),
            None => format!("{list} RETURN d AS x ORDER BY x"),
        };
    }
    // GQL reads a component of a variable alone.
    if let Some((d, name)) = x.rsplit_once("').") {
        return format!("LET d = {d}') RETURN d.`{name}` AS x");
    }
    let mut x = float_literals(x);
    for (f, unit) in [
        ("inMonths", " YEAR TO MONTH"),
        ("inSeconds", " DAY TO SECOND"),
    ] {
        if let Some(args) = x.strip_prefix(&format!("duration.{f}")) {
            x = format!("DURATION_BETWEEN{args}{unit}");
        }
    }
    for (cypher, function) in [
        ("duration.between(", "DURATION_BETWEEN("),
        ("localdatetime(", "LOCAL_DATETIME("),
        ("localtime(", "LOCAL_TIME("),
        ("datetime(", "ZONED_DATETIME("),
        ("time(", "ZONED_TIME("),
    ] {
        x = x.replace(cypher, function);
    }
    format!("RETURN {x} AS x")
}

/// The GQLSTATUS lpg raises for the Cypher expression `x`, where Neo4j
/// returns `want`: the deliberate differences of TS-21.
fn difference(x: &str, want: &str) -> Option<&'static str> {
    // A local value with a zoned one, or a time with a date.
    let between = x.starts_with("duration.") || x.starts_with("duration_between");
    if let Some((_, args)) = x.split_once('(').filter(|_| between) {
        let kind = |a: &str| match a.split('(').next().unwrap() {
            "time" => (true, false),
            "localtime" => (false, false),
            "datetime" => (true, true),
            _ => (false, true),
        };
        let (a, b) = args.split_once(", ").unwrap();
        if a != "null" && kind(a) != kind(b) {
            return Some("22G14");
        }
    }
    // Neo4j divides by the float zero and wraps an integer around.
    if x.ends_with("/ 0.0") || x.ends_with("/ -0.0") {
        return Some("22012");
    }
    if x.starts_with("duration({") && x.contains("9223372036854775807") {
        return Some("22015");
    }
    match x {
        // Its text states i64::MIN seconds and negates them.
        "duration('-PT-9223372036854775808S')" => return Some("22G0H"),
        // Neo4j ignores the second one, of another case.
        "duration({days: 1, DAYS: 2})" => return Some("22G07"),
        // The months alone pass year 9999.
        "date('2020-01-01') + duration({months: 100000, days: -3000000})"
        | "date('2020-01-01') + duration({months: 120000, days: -3652425})" => {
            return Some("22008");
        }
        // Neo4j wraps around.
        "duration('PT9223372036854775807S').milliseconds"
        | "duration('PT9223372036854775807S').microseconds"
        | "duration('PT9223372036854775807S').nanoseconds" => return Some("22015"),
        _ => {}
    }
    // The last year is 9999.
    want.starts_with('+').then_some("22008")
}

/// Every row of the recorded results: arithmetic, comparison, order, text,
/// components, addition to each temporal type, `duration.between` and
/// aggregation. An error of Neo4j is an exception of class 22 here.
#[test]
fn durations_are_those_of_neo4j() {
    let (_d, e) = db();
    let mut wrong = Vec::new();
    let mut checked = 0;
    let path = "src/query/exec/neo4j_durations.tsv";
    let table = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    let table = std::fs::read_to_string(table).expect("the recorded results");
    for line in table.lines().filter(|l| !l.starts_with('#')) {
        let (x, want) = line.split_once('\t').unwrap();
        checked += 1;
        let got = ask(&e, &gql(x)).map(|r| r.iter().map(text).collect::<Vec<_>>().join(" "));
        let ok = match (&got, difference(x, want)) {
            (Err(code), Some(status)) => code == status,
            (Err(code), None) => want == "!" && code.starts_with("22"),
            (Ok(got), None) => *got == neo4j_text(want),
            (Ok(_), Some(_)) => false,
        };
        if !ok {
            wrong.push(format!("{x}: Neo4j {want}, lpg {got:?}"));
        }
    }
    assert!(checked >= 809, "{checked} rows");
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// The three statements of rmp #451 that no duration of one half of the
/// components can answer, and what lpg adds to Neo4j: unary minus, `ABS`,
/// and an error for a factor or divisor that is not a finite number.
#[test]
fn a_duration_joins_months_days_and_seconds() {
    let (_d, e) = db();
    for (x, want) in [
        ("DURATION 'P1M' / 2", Ok("P15DT5H14M33S")),
        ("DURATION 'P5M' / 2", Ok("P2M15DT5H14M33S")),
        ("DURATION 'P1D' + DURATION 'P1M'", Ok("P1M1D")),
        ("2 * DURATION 'P1M1D'", Ok("P2M2D")),
        ("-DURATION 'P1M-2DT0.5S'", Ok("P-1M2DT-0.5S")),
        ("ABS(DURATION 'P1M-31D')", Ok("P-1M31D")),
        ("ABS(DURATION 'P1M-30D')", Ok("P1M-30D")),
        ("DURATION({days: 1, hours: NULL})", Ok("P1D")),
        ("DURATION({days: 1, centuries: 1})", Err("22G07")),
        ("DURATION({})", Err("22G07")),
        ("DURATION({days: 'a'})", Err("22G06")),
        ("DURATION 'P1D' / 0", Err("22012")),
        ("DURATION 'P1D' + 1", Err("22G03")),
        ("DURATION 'P1M' < DURATION 'P2M'", Ok("null")),
    ] {
        let got = ask(&e, &format!("RETURN {x} AS x")).map(|r| text(&r[0]));
        assert_eq!(got.as_deref().map_err(String::as_str), want, "{x}");
    }
    let day = crate::types::duration::tests::dur(0, 1, 0, 0);
    let run = |op, k: f64| {
        crate::query::functions::temporal_arith(op, &day, &Value::Float(k))
            .map_err(|err| err.code().to_owned())
    };
    use crate::query::expr::ArithOp::{Div, Mul};
    for k in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(run(Mul, k), Err("22015".into()), "* {k}");
    }
    assert_eq!(run(Div, f64::NAN), Err("22015".into()));
}

/// A mix of durations and numbers has neither a sum nor an average, in
/// either order; NULL counts for nothing.
#[test]
fn an_aggregate_of_durations_takes_durations_alone() {
    let (_d, e) = db();
    for f in ["SUM", "AVG"] {
        for list in ["[DURATION 'P1D', 1]", "[1, DURATION 'P1D']"] {
            let q = format!("FOR d IN {list} RETURN {f}(d) AS x");
            assert_eq!(ask(&e, &q), Err("22G03".into()), "{q}");
        }
        let q = format!("FOR d IN [NULL, DURATION 'P1D', NULL] RETURN {f}(d) AS x");
        assert_eq!(text(&ask(&e, &q).unwrap()[0]), "P1D", "{q}");
    }
    let q = "FOR d IN [DURATION 'P1D'] RETURN STDDEV_POP(d) AS x";
    assert_eq!(ask(&e, q), Err("22G03".into()));
    // Neo4j's sum of no row is the number 0.
    let q = "FOR d IN [DURATION 'P1D'] FILTER FALSE RETURN SUM(d) AS x";
    assert_eq!(ask(&e, q), Ok(vec![Value::Null]));
}

/// `DURATION` in a graph type takes every duration; each type of GQL takes
/// those of its own components.
#[test]
fn the_duration_types_of_a_graph_type() {
    let (_d, e) = db();
    let run = |q: &str| {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let r = rows_in(&mut tx, q, &Params::new()).map_err(|err| err.code().to_owned());
        if r.is_ok() {
            tx.commit().unwrap();
        }
        r.map(|_| ())
    };
    run(
        "CREATE GRAPH /public/g {(:A {d DURATION, ym DURATION(YEAR TO MONTH), \
         ds DURATION(DAY TO SECOND)})}",
    )
    .unwrap();
    for (d, ym, ds) in [
        ("P1M", true, false),
        ("P1D", false, true),
        ("PT1S", false, true),
        ("P1M1D", false, false),
        ("PT0S", true, true),
    ] {
        for (key, fits) in [("d", true), ("ym", ym), ("ds", ds)] {
            let q = format!("USE /public/g INSERT (:A {{{key}: DURATION '{d}'}})");
            assert_eq!(run(&q).is_ok(), fits, "{q}");
        }
    }
}
