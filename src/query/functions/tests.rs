//! The framework-driven test of the function table (rmp #112 coverage
//! matrix): seeded strings through every character-string function of
//! [`super::TABLE`], once as literals, which the binder folds
//! ([`crate::query::expr::Expr::fold`]), and once as parameters, which the
//! executor evaluates, against an oracle written from each function's
//! definition.
//!
//! The strings come from the name generator ([`crate::test_support::r#gen::names`]),
//! whose seven classes hold non-ASCII text with combining marks and astral
//! code points, reserved words, spaces only, and the quotes and backslash a
//! literal escapes, plus the empty string; Lucene's `TestUtil.randomUnicodeString`
//! draws its strings from such classes for the same reason (Lucene @
//! `3d903e3`, Apache-2.0, `lucene/test-framework/.../tests/util/TestUtil.java`).

use crate::query::exec::Params;
use crate::query::exec::tests::support::rows_in;
use crate::storage::engine::Engine;
use crate::test_support::r#gen::names;
use crate::test_support::lpg_test;
use crate::tx::Isolation;
use crate::types::Value;

/// `s` as a GQL character string literal: in single quotes, a quote
/// doubled and a backslash escaped (`src/query/lexer/mod.rs`, `quoted`).
fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

/// The rows of `text` with `params`, or its GQLSTATUS code.
fn run(e: &Engine, text: &str, params: &Params) -> Result<Vec<Vec<Value>>, String> {
    let mut tx = e.begin(Isolation::Serializable).expect("begin");
    let r = rows_in(&mut tx, text, params).map_err(|err| err.code().to_owned());
    if r.is_ok() {
        tx.commit().expect("a read-only commit");
    }
    r
}

/// The oracle: `CHAR_LENGTH`, `UPPER`, `LOWER`, `TRIM`, `LEFT(s, n)` and
/// `RIGHT(s, n)` of `s` for `n >= 0`, from their definitions: the number of
/// characters; Unicode's full case mappings; U+0020 removed at both ends
/// only (IV023); the first or last `min(n, length)` characters.
fn expected(s: &str, n: i64) -> Vec<Value> {
    let chars: Vec<char> = s.chars().collect();
    let k = usize::try_from(n).expect("n >= 0").min(chars.len());
    vec![
        Value::Int(chars.len() as i64),
        Value::string(&s.to_uppercase()),
        Value::string(&s.to_lowercase()),
        Value::string(s.trim_matches(' ')),
        Value::string(&chars[..k].iter().collect::<String>()),
        Value::string(&chars[chars.len() - k..].iter().collect::<String>()),
    ]
}

/// The statement that applies the six functions to `s` and `n`.
fn statement(s: &str, n: &str) -> String {
    format!(
        "RETURN CHAR_LENGTH({s}) AS a, UPPER({s}) AS b, LOWER({s}) AS c, TRIM({s}) AS d, \
         LEFT({s}, {n}) AS e, RIGHT({s}, {n}) AS f"
    )
}

lpg_test! {
    /// For seeded strings and lengths, every character-string function
    /// returns its definition's value whether its arguments are literals
    /// folded by the binder or parameters evaluated by the executor; a
    /// NULL argument gives NULL; a negative length fails with 22011 both
    /// ways.
    fn string_functions_equal_their_definitions_folded_and_evaluated(ctx) {
        let e = ctx.new_engine();
        let null = Params::from([("x".to_owned(), Value::Null)]);
        assert_eq!(
            run(&e, &statement("$x", "1"), &null),
            Ok(vec![vec![Value::Null; 6]]),
            "a NULL argument"
        );
        assert_eq!(
            run(&e, &statement("'ab'", "$x"), &null).map(|r| r[0][4..].to_vec()),
            Ok(vec![Value::Null; 2]),
            "a NULL length"
        );
        let mut rng = ctx.stream("strings");
        for _ in 0..ctx.at_least(200) {
            let s = if ctx.rarely() { String::new() } else { names::name(&mut rng) };
            let len = s.chars().count() as i64;
            let n = ctx.next_in(-2..=len + 2);
            let params = Params::from([
                ("s".to_owned(), Value::string(&s)),
                ("n".to_owned(), Value::Int(n)),
            ]);
            let folded = run(&e, &statement(&literal(&s), &format!("({n})")), &Params::new());
            let evaluated = run(&e, &statement("$s", "$n"), &params);
            let want = if n < 0 {
                Err("22011".to_owned())
            } else {
                Ok(vec![expected(&s, n)])
            };
            assert_eq!(folded, want, "literals: {s:?}, n = {n}");
            assert_eq!(evaluated, want, "parameters: {s:?}, n = {n}");
        }
        e.close().expect("close");
    }
}
