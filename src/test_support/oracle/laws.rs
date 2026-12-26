//! The laws of equality, order, distinctness and index keys (rmp #467), for
//! every pair of a set of generated values.
//!
//! lpg has no hash of a value: `DISTINCT`, grouping, joins and indexes use
//! the key encoding ([`key::encode_all`]), so its laws are those a hash
//! would have.

use std::cmp::Ordering;

use rand::rngs::ChaCha8Rng;

use super::ast::Cmp;
use super::r#gen::{SCALARS, Ty, value};
use super::value::{compare, equal, total};
use crate::query::expr::{CmpOp, compare as lpg_compare, equals};
use crate::test_support::r#gen::values::mixed_property_value;
use crate::types::{Value, key, total_cmp};

/// Values of every type with their extremes, lists of them, and lists that
/// are prefixes of others.
pub(crate) fn values(rng: &mut ChaCha8Rng, n: usize) -> Vec<Value> {
    let mut out = vec![Value::Null];
    while out.len() < n {
        for ty in &SCALARS {
            out.push(value(rng, ty, true));
        }
        out.push(value(rng, &Ty::Big, false));
        out.push(mixed_property_value(rng));
        let i = out.len();
        let list = |v: Vec<Value>| Value::List(v.into());
        out.push(list(vec![out[i - 1].clone()]));
        out.push(list(vec![out[i - 1].clone(), out[i - 2].clone()]));
        out.push(list(vec![out[i - 3].clone(), Value::Null]));
    }
    out
}

fn encoded(v: &Value) -> Vec<u8> {
    key::encode_all(std::slice::from_ref(v))
}

/// The first law that `a` and `b` break, by name and values.
pub(crate) fn broken(a: &Value, b: &Value) -> Option<String> {
    let order = total_cmp(a, b);
    let laws = [
        ("the order is that of the reference", order == total(a, b)),
        (
            "the order is antisymmetric",
            order == total_cmp(b, a).reverse(),
        ),
        (
            "a value equals itself in the order",
            total_cmp(a, a).is_eq(),
        ),
        ("keys sort as values", encoded(a).cmp(&encoded(b)) == order),
        (
            "equality is that of the reference",
            equals(a, b) == equal(a, b),
        ),
        ("equality is symmetric", equals(a, b) == equals(b, a)),
        (
            "equal values are not distinct",
            equals(a, b) != Some(true) || order == Ordering::Equal,
        ),
    ];
    let ops = [
        (CmpOp::Eq, Cmp::Eq),
        (CmpOp::Ne, Cmp::Ne),
        (CmpOp::Lt, Cmp::Lt),
        (CmpOp::Le, Cmp::Le),
        (CmpOp::Gt, Cmp::Gt),
        (CmpOp::Ge, Cmp::Ge),
    ];
    let law = laws
        .iter()
        .find(|(_, ok)| !ok)
        .map(|(l, _)| (*l).to_owned());
    law.or_else(|| {
        ops.into_iter().find_map(|(op, o)| {
            let got = lpg_compare(op, a, b);
            let want = compare(o, a, b).map_or(Value::Null, Value::Bool);
            (format!("{got:?}") != format!("{want:?}"))
                .then(|| format!("{op:?} is {got:?}, not {want:?}"))
        })
    })
    .map(|law| format!("{law}\n  a: {a:?}\n  b: {b:?}"))
}
