//! Tests of value type descriptors (rmp #555): the text and the bytes of a
//! type describe it, and the relation between types agrees with the values
//! that they hold.

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::{Params, SessionCtx, bind};
use crate::query::bound::{Body, Part};
use crate::query::expr::Expr;
use crate::query::graph_type::Reader;
use crate::query::parser::parse_program;
use crate::storage::engine::Engine;
use crate::test_support::r#gen::values::{number, random_value};
use crate::test_support::{OWNER, lpg_test};
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::Value;
use crate::types::value_type::{MAX_DEPTH, ValueType};

/// The descriptor of the type that `text` writes, or its GQLSTATUS.
fn try_type(e: &Engine, text: &str) -> Result<ValueType, String> {
    let text = format!("RETURN $v IS TYPED {text} AS x");
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let params = Params::from([("v".to_string(), Value::Int(1))]);
    let bound = parse_program(&text)
        .and_then(|p| bind(&text, &p, &mut tx, &SessionCtx::new(OWNER), &params))
        .map_err(|err| format!("{} {err}", err.code()))?;
    let mut found = None;
    let Some(Body::Query(q)) = &bound.body else {
        panic!("{text}")
    };
    for part in &q.parts {
        if let Part::Project(p) = part {
            for (_, x) in &p.items {
                x.walk(&mut |y| {
                    if let Expr::IsTyped(_, _, t) = y {
                        found = Some(ValueType::clone(t));
                    }
                });
            }
        }
    }
    Ok(found.expect("the type of the predicate"))
}

pub(super) fn type_of(e: &Engine, text: &str) -> ValueType {
    try_type(e, text).unwrap_or_else(|code| panic!("{text}: {code}"))
}

/// A type text; lists and records nest below `depth` 3.
pub(super) fn random_type(rng: &mut ChaCha8Rng, depth: u32) -> String {
    const PLAIN: [&str; 33] = [
        "BOOL",
        "STRING",
        "STRING(3)",
        "STRING(1, 2)",
        "CHAR(2)",
        "BYTES",
        "BYTES(1)",
        "BYTES(1, 2)",
        "BINARY(1)",
        "INT8",
        "INT",
        "INT128",
        "INT256",
        "UINT8",
        "UINT",
        "UINT256",
        "INT(3)",
        "UINT(12)",
        "DECIMAL",
        "DECIMAL(5, 2)",
        "DECIMAL(38, 0)",
        "FLOAT16",
        "FLOAT32",
        "FLOAT",
        "FLOAT128",
        "FLOAT256",
        "DATE",
        "LOCAL TIME",
        "ZONED TIME",
        "LOCAL DATETIME",
        "ZONED DATETIME",
        "DURATION(YEAR TO MONTH)",
        "DURATION(DAY TO SECOND)",
    ];
    const OTHER: [&str; 9] = [
        "NULL",
        "NOTHING",
        "PATH",
        "ANY",
        "PROPERTY VALUE",
        "RECORD",
        "NODE",
        "EDGE",
        "ANY GRAPH",
    ];
    let mut t = match rng.random_range(0..if depth < 3 { 9 } else { 6 }) {
        0..5 => PLAIN[rng.random_range(0..PLAIN.len())].to_string(),
        5 => OTHER[rng.random_range(0..OTHER.len())].to_string(),
        6 => {
            let max = ["", "[2]"][rng.random_range(0..2)];
            format!("LIST<{}>{max}", random_type(rng, depth + 1))
        }
        7 => {
            let fields: Vec<String> = ["a", "b", "`b c`"]
                .iter()
                .filter(|_| rng.random())
                .collect::<Vec<_>>()
                .into_iter()
                .map(|n| format!("{n} {}", random_type(rng, depth + 1)))
                .collect();
            format!("RECORD {{{}}}", fields.join(", "))
        }
        _ => {
            let n = rng.random_range(2..4);
            let members: Vec<String> = (0..n).map(|_| random_type(rng, depth + 1)).collect();
            return format!("ANY<{}>", members.join(" | "));
        }
    };
    // The grammar has `NOT NULL` after a decimal with a precision alone.
    if !matches!(t.as_str(), "NULL" | "NOTHING" | "DECIMAL") && rng.random_range(0..4) == 0 {
        t += " NOT NULL";
    }
    t
}

lpg_test! {
    /// A type's text and its bytes read back as the type, and no part of the
    /// bytes does.
    fn a_type_reads_back_from_its_text_and_bytes(ctx) {
        let (_d, e) = db();
        let mut rng = ctx.stream("types");
        for _ in 0..1_500 {
            let text = random_type(&mut rng, 0);
            let t = type_of(&e, &text);
            assert_eq!(type_of(&e, &t.to_string()), t, "{text}, as {t}");
            let mut bytes = Vec::new();
            t.encode(&mut bytes);
            let mut r = Reader::new(&bytes);
            assert_eq!(ValueType::decode_at(&mut r, MAX_DEPTH), Some(t.clone()), "{text}");
            assert!(r.is_empty(), "{text}");
            let cut = rng.random_range(0..bytes.len());
            let part = ValueType::decode_at(&mut Reader::new(&bytes[..cut]), MAX_DEPTH);
            assert_eq!(part, None, "{text}: {cut} of {} bytes", bytes.len());
        }
    }
}

lpg_test! {
    /// A subtype holds no value that its supertype does not; a union holds
    /// the values of its members, whatever their order.
    fn the_types_agree_with_their_values(ctx) {
        let (_d, e) = db();
        let mut rng = ctx.stream("types");
        let mut values = vec![Value::Null];
        for _ in 0..400 {
            values.push(random_value(&mut rng, 0));
            values.push(number(&mut rng));
        }
        let texts: Vec<String> = (0..90).map(|_| random_type(&mut rng, 1)).collect();
        let types: Vec<(ValueType, Vec<bool>)> = texts
            .iter()
            .map(|t| {
                let t = type_of(&e, t);
                let holds = values.iter().map(|v| t.accepts(v)).collect();
                (t, holds)
            })
            .collect();
        let mut related = 0;
        for (i, (t, a)) in types.iter().enumerate() {
            assert!(t.is_subtype_of(t), "{t}");
            assert_eq!(a[0], t.is_nullable(), "NULL is a value of {t}");
            for (j, (u, b)) in types.iter().enumerate() {
                if t.is_subtype_of(u) {
                    related += usize::from(i != j);
                    if let Some(at) = (0..values.len()).find(|&k| a[k] && !b[k]) {
                        panic!("{t} is a subtype of {u}, which lacks {:?}", values[at]);
                    }
                }
                if rng.random_range(0..10) == 0 {
                    let of = |x: &str, y: &str| type_of(&e, &format!("ANY<{x} | {y}>"));
                    let one = of(&texts[i], &texts[j]);
                    assert_eq!(one, of(&texts[j], &texts[i]), "{t} with {u}");
                    assert!(t.is_subtype_of(&one) && u.is_subtype_of(&one), "{t} with {u}");
                    for (k, v) in values.iter().enumerate() {
                        assert_eq!(one.accepts(v), a[k] || b[k], "{one}: {v:?}");
                    }
                }
            }
        }
        assert!(related > 100, "{related}");
    }
}

/// Types that cannot be declared (IL011, IL013, IL017), and references that
/// contradict themselves.
#[test]
fn types_that_do_not_exist() {
    let (_d, e) = db();
    for (text, code) in [
        ("STRING(4294967296)", "42001"),
        ("BYTES(4294967296)", "42001"),
        ("STRING(2, 1)", "42001"),
        ("CHAR(0)", "42001"),
        ("DECIMAL(39)", "42001"),
        ("DECIMAL(2, 3)", "42001"),
        ("INT(0)", "42001"),
        ("INT(77)", "42001"),
        ("RECORD {a INT, a INT}", "42000"),
        ("DIRECTED EDGE T (:A)~[:T]~(:B)", "42000"),
        ("UNDIRECTED EDGE T (:A)-[:T]->(:B)", "42000"),
    ] {
        let err = try_type(&e, text).unwrap_err();
        assert!(err.starts_with(code), "{text}: {err}");
    }
    assert!(try_type(&e, "STRING(4294967295)").is_ok());
}

/// Bytes that no version wrote are not a type: lengths and precisions over
/// the limits, a minimum over its maximum, repeated and unsorted fields.
#[test]
fn malformed_bytes_are_no_type() {
    let decode = |b: &[u8]| ValueType::decode_at(&mut Reader::new(b), MAX_DEPTH);
    let max = [0xFF, 0xFF, 0xFF, 0xFF, 0x0F];
    let over = [0x80, 0x80, 0x80, 0x80, 0x10];
    // 1 to 12: the types of 0.1.0; 0 and 21 to 31: none.
    for tag in 1..=12 {
        assert!(decode(&[tag]).is_some(), "{tag}");
        assert!(decode(&[tag | 0x80]).is_some(), "{tag}, NOT NULL");
    }
    for tag in [0, 21, 31, 48, 127] {
        assert_eq!(decode(&[tag]), None, "{tag}");
    }
    let (_d, e) = db();
    let bytes = |text: &str| {
        let mut b = Vec::new();
        type_of(&e, text).encode(&mut b);
        b
    };
    let long = bytes("STRING(4294967295)");
    let at = long.windows(5).position(|w| w == max).expect("the length");
    let mut b = long.clone();
    b[at..at + 5].copy_from_slice(&over);
    assert_eq!(decode(&b), None);
    let mut b = bytes("DECIMAL(38, 2)");
    let at = b.iter().position(|x| *x == 38).expect("the precision");
    b[at] = 39;
    assert_eq!(decode(&b), None);
    let mut b = bytes("RECORD {a INT, b INT}");
    let at = b.iter().position(|x| *x == b'b').expect("the name");
    b[at] = b'a';
    assert_eq!(decode(&b), None);
}
