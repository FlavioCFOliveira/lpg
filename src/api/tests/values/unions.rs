//! The normal form of dynamic union types: rmp #566.

use rand::RngExt;
use rand::seq::SliceRandom;

use super::*;
use crate::test_support::lpg_test;
use crate::types::value_type::{Length, TypeKind, ValueType};

/// Values of several groups, at the borders of the types of [`drawn`].
fn values() -> Vec<Value> {
    let mut out = vec![
        Value::Null,
        Value::Bool(true),
        Value::Int(1),
        Value::Float(1.5),
        string(""),
        string("abc"),
        string("abcd"),
        Value::Bytes([1, 2].into()),
    ];
    let lists: Vec<Value> = out
        .iter()
        .map(|v| Value::List([v.clone()].into()))
        .collect();
    out.extend(lists);
    out.push(Value::List([].into()));
    out.push(Value::List(
        [Value::Int(1), string("abc"), Value::Null].into(),
    ));
    out
}

/// A type drawn by `rng` that nests at most `depth` more levels.
pub(super) fn drawn(rng: &mut impl rand::Rng, depth: usize) -> ValueType {
    let length = |max| Length {
        min: 0,
        max,
        ..Length::ANY
    };
    let kind = match rng.random_range(0..if depth == 0 { 10 } else { 13 }) {
        0 => TypeKind::Nothing,
        1 => TypeKind::Null,
        2 => TypeKind::Bool,
        3 => TypeKind::String(Length::ANY),
        4 => TypeKind::String(length(3)),
        5 => TypeKind::Bytes(Length::ANY),
        6 => TypeKind::Decimal(None),
        7 => TypeKind::Float(64),
        8 => TypeKind::Property,
        9 => TypeKind::Float(32),
        10 => TypeKind::Any,
        11 => TypeKind::List(Box::new(drawn(rng, depth - 1)), rng.random_range(0..3)),
        _ => {
            let n = rng.random_range(0..4);
            return ValueType::union((0..n).map(|_| drawn(rng, depth - 1)).collect::<Vec<_>>());
        }
    };
    let t = ValueType::from(kind);
    if rng.random_bool(0.5) {
        t.not_null()
    } else {
        t
    }
}

lpg_test! {
    /// The union of types does not depend on their order, is its own normal
    /// form, holds exactly the values of its members, encompasses each, and
    /// no member of it encompasses another.
    async fn a_union_has_one_form(ctx) {
        let rng = ctx.rng();
        let values = values();
        for _ in 0..2_000 {
            let mut members: Vec<ValueType> =
                (0..rng.random_range(0..6)).map(|_| drawn(rng, 2)).collect();
            let u = ValueType::union(members.iter().cloned());
            for v in &values {
                let one = members.iter().any(|t| t.accepts(v));
                assert_eq!(u.accepts(v), one, "{members:?} holds {v:?}: {u:?}");
            }
            for t in &members {
                assert!(t.is_subtype_of(&u), "{t:?} in {u:?}");
            }
            if let TypeKind::Union(ts) = u.kind() {
                assert!(ts.len() > 1, "{u:?}");
                for (i, a) in ts.iter().enumerate() {
                    for b in &ts[i + 1..] {
                        assert!(!a.is_subtype_of(b) && !b.is_subtype_of(a), "{u:?}");
                    }
                }
            }
            assert_eq!(ValueType::union([u.clone()]), u, "{members:?}");
            members.shuffle(rng);
            assert_eq!(ValueType::union(members.iter().cloned()), u, "{members:?}");
            // In two steps.
            let (a, b) = members.split_at(members.len() / 2);
            let halves = [a, b].map(|m| ValueType::union(m.iter().cloned()));
            assert_eq!(ValueType::union(halves), u, "{members:?}");
        }
    }
}
