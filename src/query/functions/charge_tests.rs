//! The memory of the built-in functions (rmp #415) and the durations'
//! arithmetic at its limits (rmp #421).

use rand::RngExt;

use super::{ArithOp, Builds, Func, IsoDuration, TABLE, call_in, temporal_arith};
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::query::expr::{Env, LabelTest};
use crate::test_support::lpg_test;
use crate::types::Value;
use crate::types::duration::tests::dur;

/// An environment that records what is charged.
#[derive(Default)]
struct Meter {
    held: u64,
    peak: u64,
}

impl Env for Meter {
    fn param(&self, _: usize) -> Value {
        unreachable!("no expression is evaluated")
    }
    fn property(&mut self, _: &Value, _: u64) -> Result<Value, Error> {
        unreachable!("no expression is evaluated")
    }
    fn tokens(&mut self, _: &Value) -> Result<Vec<u64>, Error> {
        unreachable!("no expression is evaluated")
    }
    fn has_labels(&mut self, _: &Value, _: &LabelTest) -> Result<bool, Error> {
        unreachable!("no expression is evaluated")
    }
    fn exists(&mut self, _: usize, _: &[Value]) -> Result<bool, Error> {
        unreachable!("no expression is evaluated")
    }
    fn value_query(&mut self, _: usize, _: usize, _: &[Value]) -> Result<Value, Error> {
        unreachable!("no expression is evaluated")
    }
    fn now(&self) -> jiff::Timestamp {
        jiff::Timestamp::UNIX_EPOCH
    }
    fn principal(&self) -> &str {
        unreachable!("no expression is evaluated")
    }
    fn token(&self, _: TokenKind, _: &str) -> Option<u64> {
        unreachable!("no expression is evaluated")
    }
    fn charge(&mut self, bytes: u64) -> Result<(), Error> {
        self.held += bytes;
        self.peak = self.peak.max(self.held);
        Ok(())
    }
    fn uncharge(&mut self, bytes: u64) {
        self.held -= bytes;
    }
}

/// Large arguments for `f`, none for a function that takes none.
fn large(f: Func) -> Vec<Vec<Value>> {
    const N: usize = 50_000;
    let list = Value::List((0..N as i64).map(Value::Int).collect());
    let path = Value::Path((0..=2 * N as u64).collect());
    // One byte; two bytes whose upper case is two characters; three bytes
    // that decompose to 33 (U+FDFA), the largest growth there is.
    let texts = ["a", "\u{149}", "\u{fdfa}"].map(|c| Value::string(&c.repeat(N)));
    match f {
        Func::CharLength | Func::Upper | Func::Lower | Func::Trim | Func::Normalize(_) => {
            texts.into_iter().map(|t| vec![t]).collect()
        }
        // Also a set of as many characters as the text.
        Func::TrimOf(_, set) => {
            let mut calls: Vec<Vec<Value>> = texts.iter().map(|t| vec![t.clone()]).collect();
            if set {
                calls.extend(texts.iter().map(|t| vec![t.clone(), t.clone()]));
                calls.extend(texts.iter().map(|t| vec![Value::string("b"), t.clone()]));
            }
            calls
        }
        Func::Left | Func::Right => texts
            .into_iter()
            .map(|t| vec![t, Value::Int(N as i64 - 1)])
            .collect(),
        Func::List => vec![vec![Value::Int(1); N]],
        Func::TrimList => vec![vec![list, Value::Int(1)]],
        Func::Cardinality | Func::Size => vec![vec![list]],
        Func::PathLength | Func::Elements => vec![vec![path]],
        Func::PathJoin => vec![
            std::iter::once(Value::Node(0))
                .chain((0..N as u64).flat_map(|i| [Value::Edge(2 * i + 1), Value::Node(2 * i + 2)]))
                .collect(),
        ],
        Func::EdgesDisjoint => {
            let edges = |from: u64| Value::List((from..from + N as u64).map(Value::Edge).collect());
            vec![vec![edges(0), edges(N as u64)]]
        }
        // No argument is large, or, for a path value, the caller charges
        // it: it reads the graph.
        _ => Vec::new(),
    }
}

/// rmp #415: every built-in function charges at least the memory it takes,
/// or takes next to none, whatever the size of its arguments. A function
/// added to the table with neither fails here.
#[test]
fn every_function_charges_what_it_builds() {
    for r in TABLE {
        let calls = large(r.func);
        assert!(
            !calls.is_empty() || matches!(r.builds, Builds::Fixed) || r.func == Func::PathValue,
            "{}: a result of any size needs a case here",
            r.name
        );
        for args in calls {
            let mut env = Meter::default();
            let mut out = None;
            let heap = allocation_counter::measure(|| {
                out = Some(call_in(r.func, &args, &mut env));
            });
            let v = out.unwrap().unwrap_or_else(|e| panic!("{}: {e}", r.name));
            assert!(
                heap.bytes_max <= env.peak + 1024,
                "{}: {} bytes allocated, {} charged",
                r.name,
                heap.bytes_max,
                env.peak
            );
            let kept = u64::try_from(heap.bytes_current).unwrap();
            assert!(
                kept <= env.held + 1024 && env.held <= kept + 1024,
                "{}: {kept} bytes kept, {} charged",
                r.name,
                env.held
            );
            drop(v);
        }
    }
}

/// `n` near a power of two or a limit of `i64`, or any.
fn near(rng: &mut impl RngExt) -> i64 {
    let d = rng.random_range(-3..=3);
    match rng.random_range(0..5) {
        0 => i64::MAX.wrapping_add(d),
        1 => i64::MIN.wrapping_sub(d),
        2 => (1i64 << rng.random_range(0..63)).wrapping_add(d),
        3 => -(1i64 << rng.random_range(0..63)) + d.max(0),
        _ => d,
    }
}

/// The duration of these components, whose whole seconds among the
/// nanoseconds are first added to the seconds, or 22015 when one of the
/// terms of the average length, or that length, is outside `i64` (TS-21
/// Durations; rmp #525): the oracle's result, which nothing passes in `i128`.
fn exact([m, d, s, n]: [i128; 4]) -> Result<Value, String> {
    let carried = s + n.div_euclid(1_000_000_000);
    let (months, days) = (m * 2_629_746, d * 86_400);
    let dated = months + days;
    let fits = |x: &i128| i64::try_from(*x).is_ok();
    if ![carried, months, days, dated, dated + carried]
        .iter()
        .all(fits)
    {
        return Err("22015".to_string());
    }
    let nanos = n.rem_euclid(1_000_000_000) as i64;
    Ok(dur(m as i64, d as i64, carried as i64, nanos))
}

lpg_test! {
    /// rmp #421, #451: adding, subtracting and multiplying durations near
    /// the limits gives the exact components or 22015; a quotient times its
    /// divisor has the average length of the dividend, as near as `FLOAT64`
    /// and a truncated nanosecond allow.
    fn duration_arithmetic_is_exact_or_overflows(ctx) {
        let rng = &mut ctx.stream("durations");
        let run = |op, a: &Value, b: &Value| {
            temporal_arith(op, a, b).map_err(|e| e.code().to_string())
        };
        let parts = |v: &Value| match v {
            Value::Duration(d) => [
                i128::from(d.months()),
                i128::from(d.days()),
                i128::from(d.seconds()),
                i128::from(d.nanos()),
            ],
            other => panic!("{other:?}"),
        };
        let mut overflows = 0;
        for _ in 0..20_000 {
            let mut d = || loop {
                let mut part = |shift: u32| match rng.random_range(0..3) {
                    0 => 0,
                    1 => near(rng) >> shift,
                    _ => rng.random_range(-100..100),
                };
                let (m, d, s) = (part(22), part(17), part(0));
                let n = [0, 999_999_999, rng.random_range(0..1_000_000_000)];
                let n = n[rng.random_range(0..3)];
                if let Some(d) = IsoDuration::new(m, d, s, n) {
                    break Value::from(d);
                }
            };
            let (x, y) = (d(), d());
            let k = near(rng) >> [0, 0, 32, 55][rng.random_range(0..4)];
            let (px, py, vk) = (parts(&x), parts(&y), Value::Int(k));
            let zip = |f: fn(i128, i128) -> i128| std::array::from_fn(|i| f(px[i], py[i]));
            assert_eq!(run(ArithOp::Add, &x, &y), exact(zip(|a, b| a + b)), "{x:?} + {y:?}");
            assert_eq!(run(ArithOp::Sub, &x, &y), exact(zip(|a, b| a - b)), "{x:?} - {y:?}");
            let product = exact(px.map(|p| p * i128::from(k)));
            overflows += usize::from(product.is_err());
            assert_eq!(run(ArithOp::Mul, &x, &vk), product, "{x:?} * {k}");
            assert_eq!(run(ArithOp::Mul, &vk, &x), product, "{k} * {x:?}");
            let length = |p: [i128; 4]| {
                (p[0] * 2_629_746 + p[1] * 86_400 + p[2]) as f64 + p[3] as f64 / 1e9
            };
            match run(ArithOp::Div, &x, &vk) {
                Err(code) if k == 0 => assert_eq!(code, "22012"),
                Err(code) => {
                    // Only the limits by 1 and -1 have no result.
                    assert_eq!(code, "22015", "{x:?} / {k}");
                    assert!(k.abs() == 1, "{x:?} / {k}");
                }
                Ok(q) => {
                    let largest = px.map(|p| p.abs());
                    let scale = length(largest).max(1.0);
                    let error = (length(parts(&q)) * k as f64 - length(px)).abs();
                    assert!(
                        error <= scale * 1e-12 + (k as f64).abs() * 1e-6,
                        "{x:?} / {k} = {q:?}: {error}"
                    );
                }
            }
        }
        assert!((1_000..19_000).contains(&overflows), "{overflows} overflows");
        // The case of rmp #421, in both orders.
        let d = dur(0, 0, 1 << 62, 0);
        let k = Value::Int(1 << 57);
        for (a, b) in [(&d, &k), (&k, &d)] {
            assert_eq!(run(ArithOp::Mul, a, b), Err("22015".to_string()));
        }
    }
}
