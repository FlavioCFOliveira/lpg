//! The order of the numbers of `gds.similarity.jaccard` (rmp #603): both
//! zeros are one value, every NaN is one value, and an integer has the
//! same place among the floats as in the order of values.

use std::cmp::Ordering;

use rand::RngExt;

use super::tests_paths::int;
use crate::test_support::algo::rows;
use crate::test_support::env::Suppress;
use crate::test_support::{OWNER, TestContext, lpg_test};
use crate::types::{Value, total_cmp};
use crate::{Database, Parameters, Session};

/// A database with one session, whose memory cap is not extreme and refuses
/// no reservation at random: the statements must not end with 51N72.
async fn open(ctx: &mut TestContext) -> (Database, Session) {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let db = ctx.new_database().await;
    let s = db.session(OWNER, None, None).await.expect("a session");
    (db, s)
}

/// `gds.similarity.jaccard` of two lists.
async fn jaccard(s: &Session, a: &[Value], b: &[Value]) -> f64 {
    let args = Parameters::from([
        ("a".to_string(), Value::List(a.to_vec().into())),
        ("b".to_string(), Value::List(b.to_vec().into())),
    ]);
    let got = rows(s, "CALL gds.similarity.jaccard($a, $b)", args)
        .await
        .unwrap_or_else(|e| panic!("{a:?} and {b:?}: {e}"));
    match got[0][0] {
        Value::Float(x) => x,
        ref other => panic!("{a:?} and {b:?}: {other:?}"),
    }
}

/// The similarity of two multisets, by a search for each value.
fn counted(a: &[Value], b: &[Value]) -> f64 {
    let mut rest = b.to_vec();
    let mut inter = 0;
    for x in a {
        if let Some(i) = rest.iter().position(|y| total_cmp(x, y) == Ordering::Equal) {
            rest.swap_remove(i);
            inter += 1;
        }
    }
    let union = a.len() + b.len() - inter;
    if union == 0 {
        1.0
    } else {
        inter as f64 / union as f64
    }
}

/// A NaN with its sign bit set.
fn negative_nan() -> Value {
    Value::Float(f64::from_bits(f64::NAN.to_bits() | 1 << 63))
}

lpg_test! {
    /// rmp #603: values that are equal by number are equal for `jaccard`.
    async fn jaccard_takes_equal_numbers_as_one_value(ctx) {
        let (db, s) = open(ctx).await;
        let f = Value::Float;
        for (a, b, want) in [
            (vec![f(0.0)], vec![f(-0.0)], 1.0),
            (vec![int(0)], vec![f(-0.0)], 1.0),
            (vec![f(0.0), f(-0.0)], vec![int(0), int(0)], 1.0),
            (vec![f(f64::NAN)], vec![negative_nan()], 1.0),
            (vec![int(1), negative_nan()], vec![f(f64::NAN), f(1.0)], 1.0),
            (vec![f(0.0), int(1)], vec![f(-0.0), int(2)], 1.0 / 3.0),
        ] {
            assert_eq!(jaccard(&s, &a, &b).await, want, "{a:?} and {b:?}");
        }
        drop(s);
        db.close().await.expect("close");
    }
}

lpg_test! {
    /// rmp #603: on random lists of integers, zeros of both signs and NaN
    /// of both signs, `jaccard` ends and gives the similarity that a count
    /// by the order of values gives.
    async fn jaccard_of_random_lists_agrees_with_a_count(ctx) {
        let (db, s) = open(ctx).await;
        for _ in 0..200 {
            // More than 20 values, where the standard sort checks the order.
            let (a, b) = (numbers(ctx), numbers(ctx));
            assert_eq!(jaccard(&s, &a, &b).await, counted(&a, &b), "{a:?} and {b:?}");
        }
        drop(s);
        db.close().await.expect("close");
    }
}

/// Up to 60 numbers of a small pool.
fn numbers(ctx: &mut TestContext) -> Vec<Value> {
    let n = ctx.rng().random_range(0..=60usize);
    let pool = [
        int(0),
        int(1),
        int(-1),
        int(i64::MIN),
        int(i64::MAX),
        Value::Float(0.0),
        Value::Float(-0.0),
        Value::Float(1.0),
        Value::Float(-1.5),
        Value::Float(9_223_372_036_854_775_808.0),
        Value::Float(-9_223_372_036_854_775_808.0),
        Value::Float(f64::INFINITY),
        Value::Float(f64::NEG_INFINITY),
        Value::Float(f64::NAN),
        negative_nan(),
    ];
    (0..n).map(|_| ctx.pick(&pool).clone()).collect()
}
