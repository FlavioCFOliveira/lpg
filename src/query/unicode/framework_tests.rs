//! The framework-driven test of Unicode normalization (rmp #112 coverage
//! matrix): seeded strings through GQL `NORMALIZE` and `IS NORMALIZED`,
//! checked against the invariants that Unicode's conformance file states
//! between the five columns of each of its lines (UCD
//! `NormalizationTest.txt`, header "CONFORMANCE": c2 == toNFC(c1) ==
//! toNFC(c2) == toNFC(c3), c4 == toNFC(c4) == toNFC(c5), c3 == toNFD(c1)
//! == toNFD(c2) == toNFD(c3), c5 == toNFD(c4) == toNFD(c5), c4 == toNFKC of
//! every column, c5 == toNFKD of every column). For a seeded string *x*,
//! c1 = *x*, c2 = NFC(*x*), c3 = NFD(*x*), c4 = NFKC(*x*), c5 = NFKD(*x*).

use std::collections::BTreeMap;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use crate::query::exec::Params;
use crate::query::exec::tests::support::rows_in;
use crate::storage::engine::Engine;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::tx::Isolation;
use crate::types::Value;

/// Code point ranges where normalization does something: precomposed
/// Latin, combining marks of several classes, Greek with its iota
/// subscript, Devanagari letters with a composition exclusion and the
/// nukta, Hangul syllables and conjoining jamo, singletons (Ohm, Angstrom,
/// Kelvin), and compatibility characters (ligatures, circled and
/// full-width forms, squared words); then ASCII.
const RANGES: [(u32, u32); 14] = [
    (0x00C0, 0x017F),
    (0x0300, 0x036F),
    (0x0370, 0x03FF),
    (0x0345, 0x0345),
    (0x0915, 0x0939),
    (0x093C, 0x093C),
    (0x0958, 0x095F),
    (0xAC00, 0xD7A3),
    (0x1100, 0x1112),
    (0x1161, 0x11C2),
    (0x2126, 0x212B),
    (0xFB00, 0xFB06),
    (0x2460, 0x2473),
    (0xFF01, 0xFF5E),
];

/// One to twelve code points: each from [`RANGES`], or ASCII, or
/// rarely any scalar value.
fn string(rng: &mut ChaCha8Rng) -> String {
    (0..rng.random_range(1..=12))
        .map(|_| match rng.random_range(0..20u32) {
            0..=1 => char::from(rng.random_range(b' '..=b'~')),
            2 => loop {
                if let Some(c) = char::from_u32(rng.random_range(0..=0x10_FFFFu32)) {
                    break c;
                }
            },
            _ => {
                let (lo, hi) = RANGES[rng.random_range(0..RANGES.len())];
                char::from_u32(rng.random_range(lo..=hi)).expect("the ranges hold scalar values")
            }
        })
        .collect()
}

/// The string values of the single row `text` returns with `params`.
fn row(e: &Engine, text: &str, params: &Params) -> Vec<Value> {
    let mut tx = e.begin(Isolation::Serializable).expect("begin");
    let mut rows = rows_in(&mut tx, text, params).unwrap_or_else(|err| panic!("{text}: {err}"));
    tx.commit().expect("a read-only commit");
    assert_eq!(rows.len(), 1, "{text}");
    rows.remove(0)
}

const FORMS: [&str; 4] = ["NFC", "NFD", "NFKC", "NFKD"];

lpg_test! {
    /// For seeded strings, the four normal forms GQL's `NORMALIZE` returns
    /// satisfy the conformance invariants of Unicode's
    /// `NormalizationTest.txt`, each form `IS` its own form `NORMALIZED`,
    /// and `x IS <form> NORMALIZED` holds exactly when `x` equals its
    /// normalization.
    fn normalize_satisfies_the_unicode_conformance_invariants(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let e = ctx.new_engine();
        let first = format!(
            "RETURN {}, {}",
            FORMS.map(|f| format!("NORMALIZE($x, {f}) AS n{f}")).join(", "),
            FORMS.map(|f| format!("$x IS {f} NORMALIZED AS i{f}")).join(", ")
        );
        // Every form of every column (c2 to c5), then each column's own
        // predicate.
        let cols = ["c2", "c3", "c4", "c5"];
        let mut second: Vec<String> = Vec::new();
        for c in cols {
            for f in FORMS {
                second.push(format!("NORMALIZE(${c}, {f}) AS {c}{f}"));
            }
        }
        for (c, f) in cols.iter().zip(FORMS) {
            second.push(format!("${c} IS {f} NORMALIZED AS i{c}"));
        }
        let second = format!("RETURN {}", second.join(", "));
        let mut rng = ctx.stream("strings");
        for _ in 0..ctx.at_least(300) {
            let x = string(&mut rng);
            let r = row(&e, &first, &BTreeMap::from([("x".to_owned(), Value::string(&x))]));
            let forms: Vec<Value> = r[..4].to_vec();
            for (i, f) in FORMS.iter().enumerate() {
                assert_eq!(
                    r[4 + i],
                    Value::Bool(forms[i] == Value::string(&x)),
                    "{x:?} IS {f} NORMALIZED"
                );
            }
            let params: Params = cols
                .iter()
                .zip(&forms)
                .map(|(c, v)| ((*c).to_owned(), v.clone()))
                .collect();
            let r2 = row(&e, &second, &params);
            let (c2, c3, c4, c5) = (&forms[0], &forms[1], &forms[2], &forms[3]);
            // Rows of the second query: column c (0..4) times form f.
            let at = |c: usize, f: usize| &r2[c * 4 + f];
            let what = format!("{x:?}: NFC {c2:?}, NFD {c3:?}, NFKC {c4:?}, NFKD {c5:?}");
            for c in 0..2 {
                assert_eq!(at(c, 0), c2, "toNFC of c{} is c2, {what}", c + 2);
                assert_eq!(at(c, 1), c3, "toNFD of c{} is c3, {what}", c + 2);
            }
            for c in 2..4 {
                assert_eq!(at(c, 0), c4, "toNFC of c{} is c4, {what}", c + 2);
                assert_eq!(at(c, 1), c5, "toNFD of c{} is c5, {what}", c + 2);
            }
            for c in 0..4 {
                assert_eq!(at(c, 2), c4, "toNFKC of c{} is c4, {what}", c + 2);
                assert_eq!(at(c, 3), c5, "toNFKD of c{} is c5, {what}", c + 2);
            }
            assert_eq!(&r2[16..], vec![Value::Bool(true); 4].as_slice(), "{what}");
        }
        e.close().expect("close");
    }
}
